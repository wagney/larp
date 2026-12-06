//! The decoder of the game's barrier records (piece P23, part of N7; porto#505).
//!
//! The title gathers its barriers in batches and submits each batch as a list of groups
//! (porto `docs/re/E4-batched-barriers.md`, "Batch format"). A group descriptor is 16 bytes:
//! its type, its record count and the address of its first record. Texture groups (type 1)
//! point into an array of 64-byte texture records, buffer groups (type 2) into an array of
//! 40-byte buffer records. The records have the layout of the PC's public enhanced-barrier
//! records on x64, so the fields here keep their order and their numbers. A batch holds at
//! most 256 groups, 1,024 texture records and 1,024 buffer records.
//!
//! [`decode`] reads one batch from bytes the caller copied: the group descriptors, and each
//! record array with the address it was copied from. It returns every group in its order,
//! with its records in their order, or an error and nothing else: never a part of a batch.
//! - A group of a type other than texture or buffer is kept whole, with its descriptor, for
//!   the fallback. E4 found no global group (type 0) in the title's builders; the platform's
//!   own library may send some (E4, "Runtime callers"), and their records are in neither
//!   array.
//! - A record's resource is the address the title wrote. This module does not name it: the
//!   caller does, and reports one it cannot name.
//! - The sync, access and layout fields are kept as numbers. What they mean on the PC is
//!   `porto-sync`'s.
//!
//! Pure Rust (`std` only), no `unsafe`, no graphics API type (porto ADR 0037).

use std::fmt;

use porto_types::GameAddress;

use crate::reader::Reader;

/// The size of one group descriptor (E4, A).
pub const GROUP_BYTES: usize = 16;
/// The size of one texture record (E4, A).
pub const TEXTURE_RECORD_BYTES: usize = 64;
/// The size of one buffer record (E4, A).
pub const BUFFER_RECORD_BYTES: usize = 40;

/// The most groups in one batch: the 257th flushes the batch first (E4, A).
pub const MAX_GROUPS: usize = 256;
/// The most texture records in one batch (E4, A).
pub const MAX_TEXTURE_RECORDS: usize = 1024;
/// The most buffer records in one batch (E4, A).
pub const MAX_BUFFER_RECORDS: usize = 1024;

/// The group type of texture records (E4, A).
pub const TYPE_TEXTURE: u32 = 1;
/// The group type of buffer records (E4, A).
pub const TYPE_BUFFER: u32 = 2;

/// The flag of a texture record that lets the contents be dropped (the public value).
pub const TEXTURE_FLAG_DISCARD: u32 = 0x1;

/// One record array, as the caller copied it from the game's memory.
#[derive(Clone, Copy, Debug)]
pub struct RecordArray<'a> {
    /// The address of the first byte of `bytes` in the game's memory.
    pub base: GameAddress,
    pub bytes: &'a [u8],
}

/// One batch, as the caller copied it.
#[derive(Clone, Copy, Debug)]
pub struct Batch<'a> {
    /// The group descriptors, in their order: the batch's group count times 16 bytes.
    pub groups: &'a [u8],
    pub textures: RecordArray<'a>,
    pub buffers: RecordArray<'a>,
}

/// The two record arrays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Texture,
    Buffer,
}

impl Kind {
    pub const fn stride(self) -> usize {
        match self {
            Kind::Texture => TEXTURE_RECORD_BYTES,
            Kind::Buffer => BUFFER_RECORD_BYTES,
        }
    }

    pub const fn max_records(self) -> usize {
        match self {
            Kind::Texture => MAX_TEXTURE_RECORDS,
            Kind::Buffer => MAX_BUFFER_RECORDS,
        }
    }
}

/// One side of a barrier, as numbers: the sync scope and the access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Side {
    pub sync: u32,
    pub access: u32,
}

/// The subresources a texture record covers, in the record's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Subresources {
    /// The first level, or one subresource index when `levels` is 0.
    pub first_level_or_index: u32,
    pub levels: u32,
    pub first_layer: u32,
    pub layers: u32,
    pub first_plane: u32,
    pub planes: u32,
}

/// A 64-byte texture record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureRecord {
    pub before: Side,
    pub after: Side,
    pub layout_before: u32,
    pub layout_after: u32,
    pub resource: GameAddress,
    pub subresources: Subresources,
    pub flags: u32,
}

/// A 40-byte buffer record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferRecord {
    pub before: Side,
    pub after: Side,
    pub resource: GameAddress,
    pub offset: u64,
    pub size: u64,
}

/// A group of a type this module does not read, kept whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownGroup {
    pub group_type: u32,
    pub count: u32,
    /// The address the descriptor gives for its records.
    pub records: GameAddress,
    /// The descriptor's 16 bytes, as the title wrote them.
    pub descriptor: [u8; GROUP_BYTES],
}

/// One group of a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Group {
    Texture(Vec<TextureRecord>),
    Buffer(Vec<BufferRecord>),
    Unknown(UnknownGroup),
}

/// Why a batch was not decoded. Every case leaves the whole batch to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The group bytes are not a whole number of descriptors.
    GroupsNotWhole { bytes: usize },
    /// A record array is not a whole number of records.
    ArrayNotWhole { kind: Kind, bytes: usize },
    /// More groups than a batch holds.
    TooManyGroups { groups: usize },
    /// A record array, or one group, has more records than a batch holds.
    TooManyRecords { kind: Kind, records: usize },
    /// A group's records do not lie whole in their array: they start before it, between two
    /// records, or run past its end.
    OutsideArray {
        group: usize,
        kind: Kind,
        records: GameAddress,
        count: u32,
    },
    /// A record that an earlier group of the batch already took.
    SharedRecord {
        group: usize,
        kind: Kind,
        record: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Error::GroupsNotWhole { bytes } => {
                write!(
                    f,
                    "{bytes} bytes of groups are not whole {GROUP_BYTES}-byte groups"
                )
            }
            Error::ArrayNotWhole { kind, bytes } => write!(
                f,
                "{bytes} bytes of {kind:?} records are not whole {}-byte records",
                kind.stride()
            ),
            Error::TooManyGroups { groups } => {
                write!(f, "{groups} groups, more than the {MAX_GROUPS} of a batch")
            }
            Error::TooManyRecords { kind, records } => write!(
                f,
                "{records} {kind:?} records, more than the {} of a batch",
                kind.max_records()
            ),
            Error::OutsideArray {
                group,
                kind,
                records,
                count,
            } => write!(
                f,
                "group {group}: {count} {kind:?} records at {:#x} are not whole in their array",
                records.0
            ),
            Error::SharedRecord {
                group,
                kind,
                record,
            } => write!(
                f,
                "group {group}: {kind:?} record {record} belongs to an earlier group"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// One record array, checked, with the records the batch's groups have taken so far.
struct Array<'a> {
    kind: Kind,
    base: GameAddress,
    bytes: &'a [u8],
    taken: Vec<bool>,
}

impl<'a> Array<'a> {
    fn new(kind: Kind, array: RecordArray<'a>) -> Result<Self, Error> {
        let stride = kind.stride();
        if !array.bytes.len().is_multiple_of(stride) {
            return Err(Error::ArrayNotWhole {
                kind,
                bytes: array.bytes.len(),
            });
        }
        let records = array.bytes.len() / stride;
        if records > kind.max_records() {
            return Err(Error::TooManyRecords { kind, records });
        }
        Ok(Self {
            kind,
            base: array.base,
            bytes: array.bytes,
            taken: vec![false; records],
        })
    }

    /// The bytes of each of a group's records, in their order, marked as taken.
    fn take(
        &mut self,
        group: usize,
        records: GameAddress,
        count: u32,
    ) -> Result<Vec<&'a [u8]>, Error> {
        let kind = self.kind;
        let wanted = count as usize;
        if wanted > kind.max_records() {
            return Err(Error::TooManyRecords {
                kind,
                records: wanted,
            });
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let stride = kind.stride();
        let outside = Error::OutsideArray {
            group,
            kind,
            records,
            count,
        };
        let offset = records.0.checked_sub(self.base.0).ok_or(outside)?;
        if !offset.is_multiple_of(stride as u64) {
            return Err(outside);
        }
        let first = usize::try_from(offset / stride as u64).map_err(|_| outside)?;
        let end = first
            .checked_add(wanted)
            .filter(|&end| end <= self.taken.len())
            .ok_or(outside)?;
        if let Some(record) = (first..end).find(|&record| self.taken[record]) {
            return Err(Error::SharedRecord {
                group,
                kind,
                record,
            });
        }
        self.taken[first..end].fill(true);
        Ok((first..end)
            .map(|record| &self.bytes[record * stride..(record + 1) * stride])
            .collect())
    }
}

/// Decodes one batch: every group in its order, each with its records in their order.
pub fn decode(batch: &Batch<'_>) -> Result<Vec<Group>, Error> {
    if !batch.groups.len().is_multiple_of(GROUP_BYTES) {
        return Err(Error::GroupsNotWhole {
            bytes: batch.groups.len(),
        });
    }
    let count = batch.groups.len() / GROUP_BYTES;
    if count > MAX_GROUPS {
        return Err(Error::TooManyGroups { groups: count });
    }
    let mut textures = Array::new(Kind::Texture, batch.textures)?;
    let mut buffers = Array::new(Kind::Buffer, batch.buffers)?;
    let mut groups = Vec::with_capacity(count);
    for (index, descriptor) in batch.groups.chunks_exact(GROUP_BYTES).enumerate() {
        let descriptor: [u8; GROUP_BYTES] = descriptor.try_into().expect("a whole descriptor");
        let reader = Reader::new(&descriptor);
        let group_type = read32(&reader, 0);
        let count = read32(&reader, 4);
        let records = GameAddress(read64(&reader, 8));
        groups.push(match group_type {
            TYPE_TEXTURE => Group::Texture(
                textures
                    .take(index, records, count)?
                    .into_iter()
                    .map(texture)
                    .collect(),
            ),
            TYPE_BUFFER => Group::Buffer(
                buffers
                    .take(index, records, count)?
                    .into_iter()
                    .map(buffer)
                    .collect(),
            ),
            _ => Group::Unknown(UnknownGroup {
                group_type,
                count,
                records,
                descriptor,
            }),
        });
    }
    Ok(groups)
}

/// A texture record from its 64 bytes.
fn texture(bytes: &[u8]) -> TextureRecord {
    let r = Reader::new(bytes);
    TextureRecord {
        before: Side {
            sync: read32(&r, 0),
            access: read32(&r, 8),
        },
        after: Side {
            sync: read32(&r, 4),
            access: read32(&r, 12),
        },
        layout_before: read32(&r, 16),
        layout_after: read32(&r, 20),
        resource: GameAddress(read64(&r, 24)),
        subresources: Subresources {
            first_level_or_index: read32(&r, 32),
            levels: read32(&r, 36),
            first_layer: read32(&r, 40),
            layers: read32(&r, 44),
            first_plane: read32(&r, 48),
            planes: read32(&r, 52),
        },
        flags: read32(&r, 56),
    }
}

/// A buffer record from its 40 bytes.
fn buffer(bytes: &[u8]) -> BufferRecord {
    let r = Reader::new(bytes);
    BufferRecord {
        before: Side {
            sync: read32(&r, 0),
            access: read32(&r, 8),
        },
        after: Side {
            sync: read32(&r, 4),
            access: read32(&r, 12),
        },
        resource: GameAddress(read64(&r, 16)),
        offset: read64(&r, 24),
        size: read64(&r, 32),
    }
}

/// A field inside bytes whose length was checked against its record's size.
fn read32(reader: &Reader<'_>, offset: usize) -> u32 {
    reader.u32(offset).expect("a field inside a checked record")
}

fn read64(reader: &Reader<'_>, offset: usize) -> u64 {
    reader.u64(offset).expect("a field inside a checked record")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXTURES_AT: u64 = 0x7000_1000;
    const BUFFERS_AT: u64 = 0x7002_0000;

    // The offsets below are typed by hand from the public layout of the enhanced-barrier
    // records on x64, not taken from the decoder.

    fn group(group_type: u32, count: u32, records: u64) -> Vec<u8> {
        [
            &group_type.to_le_bytes()[..],
            &count.to_le_bytes(),
            &records.to_le_bytes(),
        ]
        .concat()
    }

    /// A texture record whose fields all differ, from `seed`.
    fn texture_bytes(seed: u32) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        let fields = [0, 4, 8, 12, 16, 20, 32, 36, 40, 44, 48, 52, 56];
        for (i, at) in fields.into_iter().enumerate() {
            b[at..at + 4].copy_from_slice(&(seed * 100 + i as u32).to_le_bytes());
        }
        b[24..32].copy_from_slice(&(0xdead_0000_0000 + u64::from(seed)).to_le_bytes());
        // The four bytes after the flags are padding: whatever they hold is not read.
        b[60..64].copy_from_slice(&[0xaa; 4]);
        b
    }

    /// A buffer record whose fields all differ, from `seed`.
    fn buffer_bytes(seed: u32) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        for (i, at) in [0, 4, 8, 12].into_iter().enumerate() {
            b[at..at + 4].copy_from_slice(&(seed * 100 + i as u32).to_le_bytes());
        }
        b[16..24].copy_from_slice(&(0xbeef_0000_0000 + u64::from(seed)).to_le_bytes());
        b[24..32].copy_from_slice(&u64::from(seed).to_le_bytes());
        b[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        b
    }

    /// A record array: its address and its bytes.
    type Array = (u64, Vec<u8>);

    fn array(base: u64, records: &[Vec<u8>]) -> Array {
        (base, records.concat())
    }

    fn batch<'a>(groups: &'a [u8], textures: &'a Array, buffers: &'a Array) -> Batch<'a> {
        Batch {
            groups,
            textures: RecordArray {
                base: GameAddress(textures.0),
                bytes: &textures.1,
            },
            buffers: RecordArray {
                base: GameAddress(buffers.0),
                bytes: &buffers.1,
            },
        }
    }

    #[test]
    fn a_texture_record_decodes_field_by_field() {
        let textures = array(TEXTURES_AT, &[texture_bytes(7)]);
        let buffers = array(BUFFERS_AT, &[]);
        let groups = group(1, 1, TEXTURES_AT);
        let expected = TextureRecord {
            before: Side {
                sync: 700,
                access: 702,
            },
            after: Side {
                sync: 701,
                access: 703,
            },
            layout_before: 704,
            layout_after: 705,
            resource: GameAddress(0xdead_0000_0007),
            subresources: Subresources {
                first_level_or_index: 706,
                levels: 707,
                first_layer: 708,
                layers: 709,
                first_plane: 710,
                planes: 711,
            },
            flags: 712,
        };
        assert_eq!(
            decode(&batch(&groups, &textures, &buffers)),
            Ok(vec![Group::Texture(vec![expected])])
        );
    }

    #[test]
    fn a_buffer_record_decodes_field_by_field() {
        let textures = array(TEXTURES_AT, &[]);
        let buffers = array(BUFFERS_AT, &[buffer_bytes(3)]);
        let groups = group(2, 1, BUFFERS_AT);
        let expected = BufferRecord {
            before: Side {
                sync: 300,
                access: 302,
            },
            after: Side {
                sync: 301,
                access: 303,
            },
            resource: GameAddress(0xbeef_0000_0003),
            offset: 3,
            size: u64::MAX,
        };
        assert_eq!(
            decode(&batch(&groups, &textures, &buffers)),
            Ok(vec![Group::Buffer(vec![expected])])
        );
    }

    #[test]
    fn a_group_takes_its_records_from_where_it_points() {
        let records = [texture_bytes(1), texture_bytes(2), texture_bytes(3)];
        let textures = array(TEXTURES_AT, &records);
        let buffers = array(BUFFERS_AT, &[]);
        // The second group's records come first in the array.
        let groups = [group(1, 1, TEXTURES_AT + 128), group(1, 2, TEXTURES_AT)].concat();
        let decoded = decode(&batch(&groups, &textures, &buffers)).unwrap();
        let syncs: Vec<Vec<u32>> = decoded
            .iter()
            .map(|g| match g {
                Group::Texture(records) => records.iter().map(|r| r.before.sync).collect(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(syncs, vec![vec![300], vec![100, 200]]);
    }

    #[test]
    fn an_unknown_group_is_kept_whole_and_takes_no_record() {
        let textures = array(TEXTURES_AT, &[texture_bytes(1)]);
        let buffers = array(BUFFERS_AT, &[]);
        for group_type in [0, 3, u32::MAX] {
            let unknown = group(group_type, 5, 0x1234_5678);
            let groups = [unknown.clone(), group(1, 1, TEXTURES_AT)].concat();
            let decoded = decode(&batch(&groups, &textures, &buffers)).unwrap();
            assert_eq!(
                decoded[0],
                Group::Unknown(UnknownGroup {
                    group_type,
                    count: 5,
                    records: GameAddress(0x1234_5678),
                    descriptor: unknown.try_into().unwrap(),
                })
            );
            assert!(matches!(&decoded[1], Group::Texture(r) if r.len() == 1));
        }
    }

    #[test]
    fn an_empty_group_needs_no_record() {
        let textures = array(TEXTURES_AT, &[]);
        let buffers = array(BUFFERS_AT, &[]);
        let groups = [group(1, 0, 0), group(2, 0, 0)].concat();
        assert_eq!(
            decode(&batch(&groups, &textures, &buffers)),
            Ok(vec![Group::Texture(vec![]), Group::Buffer(vec![])])
        );
        assert_eq!(decode(&batch(&[], &textures, &buffers)), Ok(vec![]));
    }

    #[test]
    fn short_buffers_are_errors() {
        let textures = array(TEXTURES_AT, &[texture_bytes(1)]);
        let buffers = array(BUFFERS_AT, &[buffer_bytes(1)]);
        let groups = group(1, 1, TEXTURES_AT);
        assert_eq!(
            decode(&batch(&groups[..15], &textures, &buffers)),
            Err(Error::GroupsNotWhole { bytes: 15 })
        );
        let short = (TEXTURES_AT, textures.1[..63].to_vec());
        assert_eq!(
            decode(&batch(&groups, &short, &buffers)),
            Err(Error::ArrayNotWhole {
                kind: Kind::Texture,
                bytes: 63
            })
        );
        let short = (BUFFERS_AT, buffers.1[..39].to_vec());
        assert_eq!(
            decode(&batch(&groups, &textures, &short)),
            Err(Error::ArrayNotWhole {
                kind: Kind::Buffer,
                bytes: 39
            })
        );
        // Two records asked of an array of one.
        let two = group(2, 2, BUFFERS_AT);
        assert_eq!(
            decode(&batch(&two, &textures, &buffers)),
            Err(Error::OutsideArray {
                group: 0,
                kind: Kind::Buffer,
                records: GameAddress(BUFFERS_AT),
                count: 2
            })
        );
    }

    #[test]
    fn records_outside_their_array_are_errors() {
        let textures = array(TEXTURES_AT, &[texture_bytes(1), texture_bytes(2)]);
        let buffers = array(BUFFERS_AT, &[buffer_bytes(1)]);
        // Before the array, between two records, past its end, and far away. The last one is
        // a texture group that points into the buffer array.
        let addresses = [
            TEXTURES_AT - 64,
            TEXTURES_AT + 32,
            TEXTURES_AT + 128,
            0,
            u64::MAX,
        ];
        for records in addresses.into_iter().chain([BUFFERS_AT]) {
            let groups = group(1, 1, records);
            assert_eq!(
                decode(&batch(&groups, &textures, &buffers)),
                Err(Error::OutsideArray {
                    group: 0,
                    kind: Kind::Texture,
                    records: GameAddress(records),
                    count: 1
                }),
                "{records:#x}"
            );
        }
    }

    #[test]
    fn a_record_two_groups_take_is_an_error() {
        let textures = array(TEXTURES_AT, &[texture_bytes(1), texture_bytes(2)]);
        let buffers = array(BUFFERS_AT, &[]);
        let groups = [group(1, 2, TEXTURES_AT), group(1, 1, TEXTURES_AT + 64)].concat();
        assert_eq!(
            decode(&batch(&groups, &textures, &buffers)),
            Err(Error::SharedRecord {
                group: 1,
                kind: Kind::Texture,
                record: 1
            })
        );
    }

    #[test]
    fn counts_at_the_limits_decode_and_one_more_is_an_error() {
        let no_textures = array(TEXTURES_AT, &[]);
        let no_buffers = array(BUFFERS_AT, &[]);

        let groups = group(1, 0, 0).repeat(256);
        let decoded = decode(&batch(&groups, &no_textures, &no_buffers)).unwrap();
        assert_eq!(decoded.len(), 256);
        let groups = group(1, 0, 0).repeat(257);
        assert_eq!(
            decode(&batch(&groups, &no_textures, &no_buffers)),
            Err(Error::TooManyGroups { groups: 257 })
        );

        let groups = group(1, 1024, TEXTURES_AT);
        let textures = (TEXTURES_AT, texture_bytes(1).repeat(1024));
        let decoded = decode(&batch(&groups, &textures, &no_buffers)).unwrap();
        assert!(matches!(&decoded[0], Group::Texture(r) if r.len() == 1024));
        let textures = (TEXTURES_AT, texture_bytes(1).repeat(1025));
        assert_eq!(
            decode(&batch(&groups, &textures, &no_buffers)),
            Err(Error::TooManyRecords {
                kind: Kind::Texture,
                records: 1025
            })
        );

        let groups = group(2, 1024, BUFFERS_AT);
        let buffers = (BUFFERS_AT, buffer_bytes(1).repeat(1024));
        let decoded = decode(&batch(&groups, &no_textures, &buffers)).unwrap();
        assert!(matches!(&decoded[0], Group::Buffer(r) if r.len() == 1024));
        let buffers = (BUFFERS_AT, buffer_bytes(1).repeat(1025));
        assert_eq!(
            decode(&batch(&groups, &no_textures, &buffers)),
            Err(Error::TooManyRecords {
                kind: Kind::Buffer,
                records: 1025
            })
        );

        // One group asking for more records than a batch holds, whatever its array.
        let groups = group(2, 1025, BUFFERS_AT);
        assert_eq!(
            decode(&batch(&groups, &no_textures, &no_buffers)),
            Err(Error::TooManyRecords {
                kind: Kind::Buffer,
                records: 1025
            })
        );
    }

    #[test]
    fn errors_say_where() {
        let error = Error::OutsideArray {
            group: 3,
            kind: Kind::Buffer,
            records: GameAddress(0x40),
            count: 2,
        };
        assert_eq!(
            error.to_string(),
            "group 3: 2 Buffer records at 0x40 are not whole in their array"
        );
    }
}
