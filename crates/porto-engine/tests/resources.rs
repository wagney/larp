//! Synthetic integration checks for the N4 resource join.

use porto_engine::resources::Resources;
use porto_resources::address_map::{Kind, PartnerRule, Shape};
use porto_resources::registry::{Born, Released, ResourceHandle};
use porto_types::{FenceValue, GameAddress, GameRange, ListId, QueueId, ResourceId};

fn range(start: u64, size: u64) -> GameRange {
    GameRange::new(GameAddress(start), size).unwrap()
}

fn new_handle(born: Born) -> ResourceHandle {
    let Born::New(handle) = born else {
        panic!("expected a new birth, got {born:?}")
    };
    handle
}

#[test]
fn refused_births_leave_no_partial_filing_and_keep_the_original() {
    let mut resources = Resources::new(vec![], Some(range(0x3000, 0x100)));
    let owner_range = range(0x1000, 0x100);
    let owner = new_handle(resources.birth(1, owner_range, ResourceId(1), true, Shape::buffer()));
    let incompatible = Shape {
        kind: Kind::Texture,
        width: 64,
        ..Shape::buffer()
    };

    assert_eq!(
        resources.birth(2, owner_range, ResourceId(2), true, incompatible),
        Born::Refused
    );
    assert_eq!(
        resources.birth(
            2,
            range(0x1080, 0x100),
            ResourceId(2),
            true,
            Shape::buffer()
        ),
        Born::Refused
    );
    assert_eq!(
        resources.birth(
            2,
            range(0x3000, 0x100),
            ResourceId(2),
            true,
            Shape::buffer()
        ),
        Born::Ring
    );
    assert_eq!(resources.lookup(GameAddress(0x1000)), Some(owner));
    assert!(resources.lookup(GameAddress(0x1100)).is_none());
    assert!(resources.lookup(GameAddress(0x3000)).is_none());

    let retry = new_handle(resources.birth(
        2,
        range(0x2000, 0x100),
        ResourceId(2),
        true,
        Shape::buffer(),
    ));
    assert_eq!(resources.lookup(GameAddress(0x2000)), Some(retry));
}

#[test]
fn retiring_an_alias_preserves_its_owner_and_waits_for_the_recorded_list() {
    let mut resources = Resources::new(vec![], None);
    let owner = new_handle(resources.birth(
        1,
        range(0x1000, 0x100),
        ResourceId(1),
        true,
        Shape::buffer(),
    ));
    let alias = new_handle(resources.birth(
        2,
        range(0x1020, 0x20),
        ResourceId(2),
        false,
        Shape::buffer(),
    ));
    resources.open_list(ListId(3)).unwrap();
    assert_eq!(resources.release(alias.clone(), []), Released::Alias);
    assert_eq!(
        resources.release(alias.clone(), []),
        Released::AlreadyRetired
    );
    assert_eq!(resources.lookup(GameAddress(0x1020)), Some(owner.clone()));
    assert!(resources.drain_ready().is_empty());

    resources
        .submit(&[ListId(3)], QueueId(0), FenceValue(2))
        .unwrap();
    resources.complete(QueueId(0), FenceValue(1)).unwrap();
    assert!(resources.drain_ready().is_empty());
    resources.complete(QueueId(0), FenceValue(2)).unwrap();
    assert_eq!(resources.drain_ready(), [alias]);
    assert_eq!(resources.release(owner.clone(), []), Released::Owner);
    assert_eq!(resources.drain_ready(), [owner]);
    assert!(resources.drain_ready().is_empty());
}

#[test]
fn a_seeded_100000_event_run_matches_a_small_resource_and_fence_model() {
    #[derive(Default)]
    struct Slot {
        owner: Option<ResourceHandle>,
        alias: Option<ResourceHandle>,
    }

    let mut resources = Resources::new(vec![], None);
    let mut slots: [Slot; 16] = std::array::from_fn(|_| Slot::default());
    let mut next_id = 1;
    let mut signalled = 0;
    let mut completed = 0;
    let mut pending = Vec::new();
    let mut last_retired = None;
    let mut seed = 0x05ee_d503_u64;

    for step in 0..100_000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let index = ((seed >> 8) & 15) as usize;
        let slot = &mut slots[index];
        let addr = 0x1000 + index as u64 * 0x200;
        let whole = range(addr, 0x100);
        match seed % 10 {
            0 if slot.owner.is_none() && slot.alias.is_none() => {
                let id = next_id;
                next_id += 1;
                slot.owner = Some(new_handle(resources.birth(
                    id,
                    whole,
                    ResourceId(id),
                    true,
                    Shape::buffer(),
                )));
            }
            1 if slot.owner.is_some() && slot.alias.is_none() => {
                let id = next_id;
                next_id += 1;
                slot.alias = Some(new_handle(resources.birth(
                    id,
                    range(addr + 0x20, 0x20),
                    ResourceId(id),
                    false,
                    Shape::buffer(),
                )));
            }
            2 if slot.alias.is_some() => {
                let handle = slot.alias.take().unwrap();
                assert_eq!(
                    resources.release(handle.clone(), []),
                    Released::Alias,
                    "event {step}"
                );
                pending.push((handle.clone(), signalled, None));
                last_retired = Some(handle);
            }
            3 if slot.owner.is_some() => {
                let handle = slot.owner.take().unwrap();
                assert_eq!(
                    resources.release(handle.clone(), []),
                    Released::Owner,
                    "event {step}"
                );
                pending.push((
                    handle.clone(),
                    signalled,
                    slot.alias.as_ref().map(ResourceHandle::generation),
                ));
                last_retired = Some(handle);
            }
            4 if slot.owner.is_some() => {
                let id = next_id;
                next_id += 1;
                assert_eq!(
                    resources.birth(
                        id,
                        range(addr + 0x80, 0x100),
                        ResourceId(id),
                        true,
                        Shape::buffer()
                    ),
                    Born::Refused,
                    "event {step}"
                );
                assert!(
                    resources.lookup(GameAddress(addr + 0x100)).is_none(),
                    "event {step}"
                );
            }
            5 => {
                if let Some(handle) = &last_retired {
                    assert_eq!(
                        resources.release(handle.clone(), []),
                        Released::AlreadyRetired,
                        "event {step}"
                    );
                }
            }
            6 => {
                signalled += 1;
                resources.signal(QueueId(0), FenceValue(signalled)).unwrap();
            }
            7 => {
                completed = signalled;
                resources
                    .complete(QueueId(0), FenceValue(completed))
                    .unwrap();
            }
            _ => {}
        }
        assert_eq!(
            resources.lookup(GameAddress(addr + 0x20)),
            slot.owner.as_ref().or(slot.alias.as_ref()).cloned(),
            "event {step}"
        );
        let blocked: Vec<_> = slots
            .iter()
            .filter_map(|slot| slot.alias.as_ref().map(ResourceHandle::generation))
            .chain(
                pending
                    .iter()
                    .filter(|(_, fence, _)| *fence > completed)
                    .map(|(handle, _, _)| handle.generation()),
            )
            .collect();
        let mut expected = Vec::new();
        pending.retain(|(handle, fence, dependent)| {
            if *fence <= completed && !dependent.is_some_and(|child| blocked.contains(&child)) {
                expected.push(handle.generation());
                false
            } else {
                true
            }
        });
        expected.sort_unstable();
        let mut actual: Vec<_> = resources
            .drain_ready()
            .iter()
            .map(ResourceHandle::generation)
            .collect();
        actual.sort_unstable();
        assert_eq!(actual, expected, "event {step}");
    }
}

#[test]
fn owner_waits_for_fence_ready_dependents_in_a_chain() {
    let mut resources = Resources::new(vec![], None);
    let whole = range(0x1000, 0x100);
    let buffer = Shape::buffer();
    let root = new_handle(resources.birth(1, whole, ResourceId(1), true, buffer));
    let middle = new_handle(resources.birth(2, range(0x1020, 0x40), ResourceId(2), false, buffer));
    assert_eq!(resources.release(root.clone(), []), Released::Owner);
    assert!(resources.drain_ready().is_empty());
    let leaf = new_handle(resources.birth(3, range(0x1030, 0x10), ResourceId(3), false, buffer));
    assert_eq!(resources.release(middle.clone(), []), Released::Alias);
    assert!(resources.drain_ready().is_empty());

    resources.open_list(ListId(1)).unwrap();
    assert_eq!(resources.release(leaf.clone(), []), Released::Alias);
    resources
        .submit(&[ListId(1)], QueueId(0), FenceValue(2))
        .unwrap();
    resources.complete(QueueId(0), FenceValue(1)).unwrap();
    assert!(resources.drain_ready().is_empty());
    resources.complete(QueueId(0), FenceValue(2)).unwrap();
    assert_eq!(resources.drain_ready(), [leaf, middle, root]);
    assert!(resources.drain_ready().is_empty());
}

#[test]
fn leftover_alias_refuses_a_larger_birth_but_lookup_prefers_a_new_equal_owner() {
    let mut resources = Resources::new(vec![], None);
    let buffer = Shape::buffer();
    let whole = range(0x1000, 0x100);
    let part = range(0x1020, 0x40);
    let first = new_handle(resources.birth(1, whole, ResourceId(1), true, buffer));
    let alias = new_handle(resources.birth(2, part, ResourceId(2), false, buffer));
    resources.release(first.clone(), []);
    assert_eq!(
        resources.birth(3, whole, ResourceId(3), true, buffer),
        Born::Refused
    );
    assert_eq!(resources.lookup(part.start()), Some(alias.clone()));
    let next = new_handle(resources.birth(3, part, ResourceId(3), true, buffer));
    assert_eq!(resources.lookup(part.start()), Some(next.clone()));
    resources.release(alias.clone(), []);
    assert!(resources.drain_ready().is_empty());
    resources.release(next.clone(), []);
    assert_eq!(resources.drain_ready(), [next, alias, first]);
}

#[test]
fn the_preflight_allows_configured_partners_and_counts_replacements() {
    let whole = range(0x1000, 0x100);
    let a = Shape {
        kind: Kind::Texture,
        width: 64,
        format: 1,
        family: 1,
        ..Shape::buffer()
    };
    let b = Shape {
        format: 2,
        family: 2,
        ..a
    };
    let mut with = Resources::new(vec![PartnerRule::Formats(1, 2)], None);
    let first = new_handle(with.birth(1, whole, ResourceId(1), true, a));
    let partner = new_handle(with.birth(2, whole, ResourceId(2), true, b));
    assert_eq!(with.release(first.clone(), []), Released::Owner);
    assert_eq!(with.drain_ready(), [first]);
    assert_eq!(with.lookup(whole.start()), Some(partner));
    assert_eq!(with.replacement_refusals(), 0);

    let mut without = Resources::new(vec![], None);
    let first = new_handle(without.birth(1, whole, ResourceId(1), true, a));
    assert_eq!(
        without.birth(2, whole, ResourceId(2), true, b),
        Born::Refused
    );
    assert_eq!(without.lookup(whole.start()), Some(first));
    assert_eq!(without.replacement_refusals(), 1);
    assert_eq!(without.registry_counters().map_refused, 1);
}
