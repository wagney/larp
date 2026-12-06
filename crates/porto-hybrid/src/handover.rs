//! What a change of owner forces (piece P11, part of N3; porto#479).
//!
//! Handover tracks the previous owner by engine context, independent of pooled list IDs.

use std::collections::BTreeMap;

use porto_types::ContextId;

use crate::{eligibility::StateGroup, router::Owner};

/// Work the caller must apply before recording on the new part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rebind {
    /// Force every dirty group, clear the engine's binding caches and mirrors, and
    /// start with an empty host binding cache for the new owner.
    Handover(Owner),
    /// A fresh native part after a memory wait needs all active bindings again.
    NativeWait,
}

impl Rebind {
    /// Every state group needs a fresh flush on this part.
    pub fn dirty_groups(self) -> &'static [StateGroup] {
        &StateGroup::ALL
    }
}

#[derive(Default)]
pub(crate) struct Handover {
    // A present context with no confirmed owner has a handover outstanding.
    confirmed_owner: BTreeMap<ContextId, Option<Owner>>,
}

impl Handover {
    pub(crate) fn begin(&mut self, context: ContextId, owner: Owner) -> Option<Rebind> {
        let confirmed = self.confirmed_owner.entry(context).or_insert(Some(owner));
        if *confirmed == Some(owner) {
            return None;
        }
        *confirmed = None;
        Some(Rebind::Handover(owner))
    }

    pub(crate) fn invalidate(&mut self, context: ContextId) {
        self.confirmed_owner.insert(context, None);
    }

    pub(crate) fn confirm(&mut self, context: ContextId, owner: Owner) {
        self.confirmed_owner.insert(context, Some(owner));
    }
}
