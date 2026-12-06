//! The game's barriers, read and passed through the legaliser (piece P23, part of N7; porto#505).
//!
//! [`legalise_batch`] takes one batch of the title's barriers as bytes, decodes it with
//! `porto-model`'s [`barrier_records`], and passes each group to `porto-sync`'s
//! [`legalise_group`] for the queue the list runs on. It returns one [`Outcome`] per group, in
//! the order of the bytes, and each native group keeps its barriers in their order.
//!
//! A group goes back to the fallback whole, never in part:
//! - a group of a type the decoder does not read (it is counted by the legaliser, which says
//!   when the type is seen first on this queue);
//! - a group with a record whose resource the caller cannot name: every such record is
//!   reported, with its index and the address the title wrote, and none is guessed;
//! - a texture group with a flag other than the discard flag, which the legaliser has no
//!   field for.
//!
//! A group with an unnamed record goes back as [`Fallback::Unnamed`] even if a texture record
//! also has an unknown flag: the flags are checked only once every resource is named.
//!
//! A batch that does not decode is an error, and goes back to the fallback whole.
//!
//! **Subresources:** the legaliser receives no subresource range. Its rewrites read only the
//! record's own fields and the queue, and the one thing it takes from the tracker is the
//! access before a barrier whose access before is common. That access is asked for the
//! record's range ([`Resources::prior`]): a caller that tracks subresources one by one
//! answers only when every subresource in the range has the same access, and the common
//! access is then kept. [`Native::subresources`] is the range the caller applies the
//! legalised barrier to; reconciling the layouts the tracker holds for it is the caller's.
//!
//! **Not here:** the hooks that read a batch from the game's memory, which queue a list runs
//! on, and the state of a resource between lists. The caller gives the last access it tracks
//! for each resource, if any ([`Resources::prior`]).

use porto_model::barrier_records::{
    self, Batch, BufferRecord, Group, Subresources, TEXTURE_FLAG_DISCARD, TextureRecord,
    UnknownGroup,
};
use porto_sync::barriers::{
    Access, BufferBarrier, Counters, Entry, GameGroup, GroupOutcome, Layout, Queue, Scope,
    SyncScope, TextureBarrier, legalise_group,
};
use porto_types::{GameAddress, ResourceId};

/// What the caller knows of the game's resources.
pub trait Resources {
    /// The resource the title wrote as `address`, or `None` if the caller cannot name it.
    fn name(&self, address: GameAddress) -> Option<ResourceId>;

    /// The last tracked access of `resource`, if the caller tracks one: for a texture, of the
    /// `subresources` the record names (`None` for a buffer). A caller that tracks
    /// subresources one by one gives `None` unless they all have the same access.
    fn prior(&self, resource: ResourceId, subresources: Option<Subresources>) -> Option<Access>;
}

/// One barrier of a native group: the legalised barrier and the resource it is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Native {
    pub resource: ResourceId,
    /// The texture's subresources, as the title wrote them; `None` for a buffer.
    pub subresources: Option<Subresources>,
    pub entry: Entry,
}

/// A record whose resource the caller could not name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unnamed {
    /// The record's index in its group.
    pub record: usize,
    /// The address the title wrote.
    pub resource: GameAddress,
}

/// Why a group goes back to the fallback, with the group as it was decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// A group type the decoder does not read. `first` is the legaliser's: true the first
    /// time this type is seen on this queue.
    UnknownType { group: UnknownGroup, first: bool },
    /// Records whose resource the caller could not name, every one of them.
    Unnamed { group: Group, unnamed: Vec<Unnamed> },
    /// A texture record with a flag other than the discard flag: the first one.
    UnknownFlags {
        group: Group,
        record: usize,
        flags: u32,
    },
}

/// What becomes of one group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every barrier of the group, legalised, in its order.
    Native(Vec<Native>),
    Fallback(Fallback),
}

/// Decodes `batch` and legalises each group for `queue`, in the order of the bytes.
pub fn legalise_batch(
    batch: &Batch<'_>,
    queue: Queue,
    resources: &impl Resources,
    counters: &mut Counters,
) -> Result<Vec<Outcome>, barrier_records::Error> {
    let groups = barrier_records::decode(batch)?;
    Ok(groups
        .into_iter()
        .map(|group| legalise(group, queue, resources, counters))
        .collect())
}

fn legalise(
    group: Group,
    queue: Queue,
    resources: &impl Resources,
    counters: &mut Counters,
) -> Outcome {
    let addresses: Vec<GameAddress> = match &group {
        Group::Unknown(unknown) => {
            let outcome = legalise_group(
                GameGroup::Unknown {
                    group_type: unknown.group_type,
                    count: unknown.count,
                },
                queue,
                &[],
                counters,
            );
            // `legalise_group` answers an unknown group from its own `GameGroup::Unknown` arm,
            // before it reads any barrier; only that arm returns `GroupOutcome::Unknown`.
            let GroupOutcome::Unknown { first, .. } = outcome else {
                unreachable!("the legaliser gives an unknown group back as unknown");
            };
            return Outcome::Fallback(Fallback::UnknownType {
                group: *unknown,
                first,
            });
        }
        Group::Texture(records) => records.iter().map(|r| r.resource).collect(),
        Group::Buffer(records) => records.iter().map(|r| r.resource).collect(),
    };

    let names: Vec<Option<ResourceId>> = addresses.iter().map(|&a| resources.name(a)).collect();
    let unnamed: Vec<Unnamed> = names
        .iter()
        .zip(&addresses)
        .enumerate()
        .filter(|(_, (name, _))| name.is_none())
        .map(|(record, (_, &resource))| Unnamed { record, resource })
        .collect();
    if !unnamed.is_empty() {
        return Outcome::Fallback(Fallback::Unnamed { group, unnamed });
    }
    let names: Vec<ResourceId> = names.into_iter().flatten().collect();

    // Only a group whose resources are all named reaches here, so `Unnamed` wins over a flag.

    if let Group::Texture(records) = &group
        && let Some((record, r)) = records
            .iter()
            .enumerate()
            .find(|(_, r)| r.flags & !TEXTURE_FLAG_DISCARD != 0)
    {
        let flags = r.flags;
        return Outcome::Fallback(Fallback::UnknownFlags {
            group,
            record,
            flags,
        });
    }

    let (game_group, subresources): (GameGroup, Vec<Option<Subresources>>) = match &group {
        Group::Texture(records) => (
            GameGroup::Texture(records.iter().map(texture).collect()),
            records.iter().map(|r| Some(r.subresources)).collect(),
        ),
        Group::Buffer(records) => (
            GameGroup::Buffer(records.iter().map(buffer).collect()),
            vec![None; records.len()],
        ),
        Group::Unknown(_) => unreachable!("returned above"),
    };
    let prior: Vec<Option<Access>> = names
        .iter()
        .zip(&subresources)
        .map(|(&id, &range)| resources.prior(id, range))
        .collect();
    // `legalise_group` answers a texture or buffer group from its known arms, which return
    // `GroupOutcome::Legal` with one entry per barrier.
    let GroupOutcome::Legal(entries) = legalise_group(game_group, queue, &prior, counters) else {
        unreachable!("the legaliser gives a known group back legalised");
    };
    Outcome::Native(
        entries
            .into_iter()
            .zip(names)
            .zip(subresources)
            .map(|((entry, resource), subresources)| Native {
                resource,
                subresources,
                entry,
            })
            .collect(),
    )
}

fn scope(side: barrier_records::Side) -> Scope {
    Scope {
        sync: SyncScope(side.sync),
        access: Access(side.access),
    }
}

fn texture(r: &TextureRecord) -> TextureBarrier {
    TextureBarrier {
        before: scope(r.before),
        after: scope(r.after),
        layout_before: Layout(r.layout_before),
        layout_after: Layout(r.layout_after),
        discard: r.flags & TEXTURE_FLAG_DISCARD != 0,
    }
}

fn buffer(r: &BufferRecord) -> BufferBarrier {
    BufferBarrier {
        before: scope(r.before),
        after: scope(r.after),
        offset: r.offset,
        size: r.size,
    }
}
