//! The join of P23 (porto#505): the title's barrier batches, from hand-built bytes, through
//! the decoder and the legaliser.

use std::collections::HashMap;

use porto_engine::barriers::{Fallback, Native, Outcome, Resources, Unnamed, legalise_batch};
use porto_model::barrier_records::{Batch, Error, Group, Kind, RecordArray, Subresources};
use porto_sync::barriers::{Access, Barrier, Counters, Layout, Queue, Repairs, SyncScope};
use porto_types::{GameAddress, ResourceId};

const TEXTURES_AT: u64 = 0x7000_1000;
const BUFFERS_AT: u64 = 0x7002_0000;

// The offsets are typed by hand from the public layout of the enhanced-barrier records on
// x64.

fn group(group_type: u32, count: u32, records: u64) -> Vec<u8> {
    [
        &group_type.to_le_bytes()[..],
        &count.to_le_bytes(),
        &records.to_le_bytes(),
    ]
    .concat()
}

/// The fields of one side of a barrier: sync scope, access, and a texture's layout.
#[derive(Clone, Copy)]
struct Side(u32, u32, u32);

const SHADER_READ: Side = Side(
    SyncScope::COMPUTE_SHADING.0,
    Access::SHADER_RESOURCE.0,
    Layout::SHADER_RESOURCE.0,
);
const UNORDERED: Side = Side(
    SyncScope::COMPUTE_SHADING.0,
    Access::UNORDERED_ACCESS.0,
    Layout::UNORDERED_ACCESS.0,
);

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn texture(resource: u64, before: Side, after: Side, first_level: u32, flags: u32) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    put32(&mut b, 0, before.0);
    put32(&mut b, 4, after.0);
    put32(&mut b, 8, before.1);
    put32(&mut b, 12, after.1);
    put32(&mut b, 16, before.2);
    put32(&mut b, 20, after.2);
    put64(&mut b, 24, resource);
    // The range: each field a different value, from `first_level`.
    put32(&mut b, 32, first_level);
    put32(&mut b, 36, first_level + 1);
    put32(&mut b, 40, first_level + 2);
    put32(&mut b, 44, first_level + 3);
    put32(&mut b, 48, first_level + 4);
    put32(&mut b, 52, first_level + 5);
    put32(&mut b, 56, flags);
    b
}

fn buffer(resource: u64, before: Side, after: Side) -> Vec<u8> {
    let mut b = vec![0u8; 40];
    put32(&mut b, 0, before.0);
    put32(&mut b, 4, after.0);
    put32(&mut b, 8, before.1);
    put32(&mut b, 12, after.1);
    put64(&mut b, 16, resource);
    put64(&mut b, 32, u64::MAX);
    b
}

/// A batch's bytes: the groups and the two record arrays.
struct Bytes {
    groups: Vec<u8>,
    textures: Vec<u8>,
    buffers: Vec<u8>,
}

impl Bytes {
    fn batch(&self) -> Batch<'_> {
        Batch {
            groups: &self.groups,
            textures: RecordArray {
                base: GameAddress(TEXTURES_AT),
                bytes: &self.textures,
            },
            buffers: RecordArray {
                base: GameAddress(BUFFERS_AT),
                bytes: &self.buffers,
            },
        }
    }
}

/// The caller's resources: the address the title writes is the resource's id plus a base.
#[derive(Default)]
struct Known {
    names: HashMap<u64, ResourceId>,
    /// Keyed by the resource and the range asked for.
    prior: HashMap<(ResourceId, Option<Subresources>), Access>,
}

impl Known {
    fn with(addresses: impl IntoIterator<Item = u64>) -> Self {
        let names = addresses
            .into_iter()
            .map(|a| (a, ResourceId(a & 0xffff)))
            .collect();
        Self {
            names,
            ..Self::default()
        }
    }
}

impl Resources for Known {
    fn name(&self, address: GameAddress) -> Option<ResourceId> {
        self.names.get(&address.0).copied()
    }

    fn prior(&self, resource: ResourceId, subresources: Option<Subresources>) -> Option<Access> {
        self.prior.get(&(resource, subresources)).copied()
    }
}

const fn address(id: u64) -> u64 {
    0x5500_0000_0000 + id
}

fn natives(outcome: &Outcome) -> &[Native] {
    match outcome {
        Outcome::Native(natives) => natives,
        other => panic!("{other:?}"),
    }
}

#[test]
fn groups_and_barriers_keep_their_order_from_bytes_to_result() {
    // Texture records: ids 1, 2 (group 0) and 5 (group 3). Buffer records: id 3 (group 1)
    // and 6, 7 (group 4). Group 2 is of a type the decoder does not read.
    let textures = [
        texture(address(1), SHADER_READ, UNORDERED, 10, 0),
        texture(address(2), UNORDERED, SHADER_READ, 20, 0),
        texture(address(5), SHADER_READ, UNORDERED, 50, 0),
    ];
    let buffers = [
        buffer(address(3), SHADER_READ, UNORDERED),
        buffer(address(6), UNORDERED, SHADER_READ),
        buffer(address(7), SHADER_READ, UNORDERED),
    ];
    let bytes = Bytes {
        groups: [
            group(1, 2, TEXTURES_AT),
            group(2, 1, BUFFERS_AT),
            group(0, 4, 0x9999_0000),
            group(1, 1, TEXTURES_AT + 128),
            group(2, 2, BUFFERS_AT + 40),
        ]
        .concat(),
        textures: textures.concat(),
        buffers: buffers.concat(),
    };
    let known = Known::with([1, 2, 3, 5, 6, 7].map(address));
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters).unwrap();

    assert_eq!(outcomes.len(), 5);
    let ids =
        |outcome: &Outcome| -> Vec<u64> { natives(outcome).iter().map(|n| n.resource.0).collect() };
    assert_eq!(ids(&outcomes[0]), vec![1, 2]);
    assert_eq!(ids(&outcomes[1]), vec![3]);
    assert!(matches!(
        &outcomes[2],
        Outcome::Fallback(Fallback::UnknownType { group, first: true })
            if group.group_type == 0 && group.count == 4
    ));
    assert_eq!(ids(&outcomes[3]), vec![5]);
    assert_eq!(ids(&outcomes[4]), vec![6, 7]);

    // Each barrier is of its group's kind, with its own fields.
    // A texture barrier keeps the part of the texture it changes: levels, layers and planes.
    let range = |first: u32| Subresources {
        first_level_or_index: first,
        levels: first + 1,
        first_layer: first + 2,
        layers: first + 3,
        first_plane: first + 4,
        planes: first + 5,
    };
    let parts: Vec<Option<Subresources>> = natives(&outcomes[0])
        .iter()
        .map(|n| n.subresources)
        .collect();
    assert_eq!(parts, vec![Some(range(10)), Some(range(20))]);
    assert_eq!(natives(&outcomes[3])[0].subresources, Some(range(50)));
    for native in natives(&outcomes[0]) {
        assert!(matches!(
            native.entry.legalised.barrier,
            Barrier::Texture(_)
        ));
    }
    for native in natives(&outcomes[4]) {
        assert!(matches!(native.entry.legalised.barrier, Barrier::Buffer(_)));
        assert_eq!(native.subresources, None);
    }
    let Barrier::Texture(second) = natives(&outcomes[0])[1].entry.legalised.barrier else {
        unreachable!()
    };
    assert_eq!(second.layout_before, Layout::UNORDERED_ACCESS);
    assert_eq!(second.layout_after, Layout::SHADER_RESOURCE);
    assert_eq!(counters.unknown_group_type, 1);
}

#[test]
fn every_barrier_goes_through_the_legaliser() {
    // A depth-stencil write with the common layout: the legaliser gives it the depth-stencil
    // layout.
    let depth = Side(SyncScope::DEPTH_STENCIL.0, Access::DEPTH_STENCIL_WRITE.0, 0);
    let bytes = Bytes {
        groups: group(1, 1, TEXTURES_AT),
        textures: texture(address(1), depth, SHADER_READ, 0, 0),
        buffers: Vec::new(),
    };
    let known = Known::with([address(1)]);
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters).unwrap();
    let entry = natives(&outcomes[0])[0].entry;
    assert!(
        entry
            .legalised
            .repairs
            .contains(Repairs::DEPTH_LAYOUT_REPAIRED)
    );
    assert!(entry.first);
    let Barrier::Texture(out) = entry.legalised.barrier else {
        unreachable!()
    };
    assert_eq!(out.layout_before, Layout::DEPTH_STENCIL_WRITE);
    assert_eq!(counters.depth_layout_repaired, 1);
}

#[test]
fn the_caller_s_tracked_access_reaches_the_legaliser() {
    // A common access before the barrier becomes the tracked one.
    let common = Side(SyncScope::COMPUTE_SHADING.0, Access::COMMON.0, 0);
    let bytes = Bytes {
        groups: group(2, 1, BUFFERS_AT),
        textures: Vec::new(),
        buffers: buffer(address(4), common, SHADER_READ),
    };
    let mut known = Known::with([address(4)]);
    known
        .prior
        .insert((ResourceId(4), None), Access::UNORDERED_ACCESS);
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters).unwrap();
    let Barrier::Buffer(out) = natives(&outcomes[0])[0].entry.legalised.barrier else {
        unreachable!()
    };
    assert_eq!(out.before.access, Access::UNORDERED_ACCESS);
    assert_eq!(counters.access_common_remapped, 1);
}

#[test]
fn a_ranged_texture_record_asks_for_the_access_of_its_range_only() {
    // Two records on one texture, for two ranges; the caller tracks only the first range.
    let common = Side(
        SyncScope::COMPUTE_SHADING.0,
        Access::COMMON.0,
        Layout::UNORDERED_ACCESS.0,
    );
    let bytes = Bytes {
        groups: group(1, 2, TEXTURES_AT),
        textures: [
            texture(address(6), common, SHADER_READ, 2, 0),
            texture(address(6), common, SHADER_READ, 20, 0),
        ]
        .concat(),
        buffers: Vec::new(),
    };
    let range = |first: u32| Subresources {
        first_level_or_index: first,
        levels: first + 1,
        first_layer: first + 2,
        layers: first + 3,
        first_plane: first + 4,
        planes: first + 5,
    };
    let mut known = Known::with([address(6)]);
    known
        .prior
        .insert((ResourceId(6), Some(range(2))), Access::UNORDERED_ACCESS);
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters).unwrap();
    let natives = natives(&outcomes[0]);
    let before = |native: &Native| match native.entry.legalised.barrier {
        Barrier::Texture(t) => t.before.access,
        other => panic!("{other:?}"),
    };
    // The tracked range takes its access; the other range keeps the common one.
    assert_eq!(before(&natives[0]), Access::UNORDERED_ACCESS);
    assert_eq!(before(&natives[1]), Access::COMMON);
    // The range reaches the result only as `subresources`, for the caller to apply.
    assert_eq!(natives[0].subresources, Some(range(2)));
    assert_eq!(natives[1].subresources, Some(range(20)));
    assert_eq!(counters.access_common_remapped, 1);
}

#[test]
fn a_resource_the_caller_cannot_name_is_reported_never_guessed() {
    let textures = [
        texture(address(1), SHADER_READ, UNORDERED, 0, 0),
        texture(address(8), SHADER_READ, UNORDERED, 0, 0),
        texture(address(2), SHADER_READ, UNORDERED, 0, 0),
        texture(address(9), SHADER_READ, UNORDERED, 0, 0),
    ];
    let bytes = Bytes {
        groups: [group(1, 3, TEXTURES_AT), group(1, 1, TEXTURES_AT + 192)].concat(),
        textures: textures.concat(),
        buffers: Vec::new(),
    };
    // 8 is unknown; 9 is known, so the second group stays native.
    let known = Known::with([1, 2, 9].map(address));
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters).unwrap();
    let Outcome::Fallback(Fallback::Unnamed { group, unnamed }) = &outcomes[0] else {
        panic!("{:?}", outcomes[0]);
    };
    assert_eq!(
        unnamed,
        &vec![Unnamed {
            record: 1,
            resource: GameAddress(address(8)),
        }]
    );
    // The group comes back whole, as decoded.
    assert!(matches!(group, Group::Texture(records) if records.len() == 3));
    assert_eq!(natives(&outcomes[1]).len(), 1);
    // Nothing of the unnamed group reached the legaliser.
    assert_eq!(counters.legaliser_adjustments, 0);
}

#[test]
fn every_unnamed_record_of_a_group_is_reported() {
    let buffers = [
        buffer(address(1), SHADER_READ, UNORDERED),
        buffer(address(2), SHADER_READ, UNORDERED),
        buffer(address(3), SHADER_READ, UNORDERED),
    ];
    let bytes = Bytes {
        groups: group(2, 3, BUFFERS_AT),
        textures: Vec::new(),
        buffers: buffers.concat(),
    };
    let known = Known::with([address(2)]);
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Compute, &known, &mut counters).unwrap();
    let Outcome::Fallback(Fallback::Unnamed { unnamed, .. }) = &outcomes[0] else {
        panic!("{:?}", outcomes[0]);
    };
    let records: Vec<usize> = unnamed.iter().map(|u| u.record).collect();
    assert_eq!(records, vec![0, 2]);
}

#[test]
fn a_texture_flag_the_legaliser_cannot_carry_sends_the_group_back() {
    let undefined = Side(SyncScope::NONE.0, Access::NO_ACCESS.0, Layout::UNDEFINED.0);
    let textures = [
        texture(address(1), undefined, SHADER_READ, 0, 0x1),
        texture(address(2), SHADER_READ, UNORDERED, 0, 0x4),
    ];
    let bytes = Bytes {
        groups: [group(1, 1, TEXTURES_AT), group(1, 1, TEXTURES_AT + 64)].concat(),
        textures: textures.concat(),
        buffers: Vec::new(),
    };
    let known = Known::with([1, 2].map(address));
    let mut counters = Counters::default();
    let outcomes = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters).unwrap();
    // The discard flag is carried.
    let Barrier::Texture(out) = natives(&outcomes[0])[0].entry.legalised.barrier else {
        unreachable!()
    };
    assert!(out.discard);
    assert!(matches!(
        &outcomes[1],
        Outcome::Fallback(Fallback::UnknownFlags {
            record: 0,
            flags: 0x4,
            ..
        })
    ));
}

#[test]
fn a_batch_that_does_not_decode_is_an_error_and_nothing_else() {
    let bytes = Bytes {
        groups: [group(1, 1, TEXTURES_AT), group(1, 1, TEXTURES_AT + 64)].concat(),
        textures: texture(address(1), SHADER_READ, UNORDERED, 0, 0),
        buffers: Vec::new(),
    };
    let known = Known::with([address(1)]);
    let mut counters = Counters::default();
    let result = legalise_batch(&bytes.batch(), Queue::Direct, &known, &mut counters);
    assert_eq!(
        result,
        Err(Error::OutsideArray {
            group: 1,
            kind: Kind::Texture,
            records: GameAddress(TEXTURES_AT + 64),
            count: 1,
        })
    );
    // The first group, which decoded, was not legalised either.
    assert_eq!(counters.legaliser_adjustments, 0);
    assert_eq!(counters.unknown_group_type, 0);
}

#[test]
fn an_unknown_group_type_is_first_once_per_queue() {
    let bytes = Bytes {
        groups: [group(0, 1, 0), group(0, 2, 0), group(7, 1, 0)].concat(),
        textures: Vec::new(),
        buffers: Vec::new(),
    };
    let known = Known::default();
    let mut counters = Counters::default();
    let mut firsts = Vec::new();
    for queue in [Queue::Direct, Queue::Compute] {
        let outcomes = legalise_batch(&bytes.batch(), queue, &known, &mut counters).unwrap();
        firsts.extend(outcomes.iter().map(|o| match o {
            Outcome::Fallback(Fallback::UnknownType { first, .. }) => *first,
            other => panic!("{other:?}"),
        }));
    }
    assert_eq!(firsts, vec![true, false, true, true, false, true]);
    assert_eq!(counters.unknown_group_type, 6);
}
