//! The engine's own resource object (piece P38, part of N4; porto#536).
//!
//! The game announces a resource's birth and death by the address of its own object: a
//! 0x50-byte header that buffers and textures share (porto `docs/re/E3-resource-object.md`,
//! B unless a line says otherwise). This decoder reads, from a copy of that header's bytes,
//! the fields the join needs, into our own types. Offsets are those of build 1.0.2.1, kept as
//! data in [`Layout`].
//!
//! - **Buffer or texture.** A buffer has `0x100` at `+0xe`, or bit 9 of `+0xe` set (E3's
//!   bits 3–4 row). `0x104` is read as a buffer too: bit 2 is the constant-buffer slot that
//!   the buffer creator itself sets (E3, A), so it is that buffer with its slot (B). Anything
//!   else is a texture.
//! - **A buffer** gives its range: the address at `+0x18`, and the element count at `+0x8`
//!   times the 12-bit stride at `+0xc`. It also gives its arena (bits 0–1 of `+0x10`: 0 or 1
//!   garlic, 2 or 3 onion, A for the allocator's choice) and whether it owns its memory
//!   (bit 2 of `+0x10`, set when the allocator gave the memory; clear for a buffer made over
//!   an address its creator already held).
//! - **A texture** gives its address only. Its shape and size come from the caller, because
//!   this decoder does not read the texture description at `+0x38`–`+0x4c`.
//!
//! **What is an error, never a guess:**
//! - a short read;
//! - a buffer with bit 2 of `+0xe`: its `+0x38` holds a constant-buffer slot, not an address
//!   (E3, A), and a native buffer of that kind is not written yet;
//! - a value E3 leaves unnamed: the stride's top 4 bits, and a buffer's CPU-access class 3
//!   (bits 3–4 of `+0x10`; E3 names 0, 1 and 2, and asks whether 3 is ever used);
//! - a buffer of no bytes, or one whose end is past the last address.
//!
//! A texture's bits of `+0x10` are not read: E3 shows that its bit 2 is written both from
//! the description's memory kind and after an allocation, and that its bit 4 comes from a
//! count, so neither says alone who owns its memory.

use std::fmt;

use porto_types::{GameAddress, GameRange};

use crate::reader::{Reader, ShortRead};

/// Where the fields lie in the header, from its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The bytes to copy from the object's address.
    pub size: usize,
    /// A buffer's element count, 32 bits.
    pub count: usize,
    /// A buffer's stride, the low 12 bits of 16.
    pub stride: usize,
    /// The flags, 16 bits.
    pub flags: usize,
    /// The pool class and ownership bits, 8.
    pub pool: usize,
    /// The resource's address, 64 bits.
    pub address: usize,
}

impl Layout {
    /// Build 1.0.2.1 (E3).
    pub const V1_0_2_1: Self = Self {
        size: 0x50,
        count: 0x8,
        stride: 0xc,
        flags: 0xe,
        pool: 0x10,
        address: 0x18,
    };
}

/// The memory a buffer's arena gives (E3: the allocator's choice is A, the names B).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arena {
    /// Write-combined: the CPU writes, the GPU reads. Bits 0–1 equal to 0 or 1.
    Garlic,
    /// CPU-cached. Bits 0–1 equal to 2 or 3.
    Onion,
}

/// Who reads a buffer from the CPU: bits 3–4 of `+0x10`, for buffers only (E3, B).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CpuAccess {
    /// 0.
    None,
    /// 1: the CPU writes it (the upload heap's case on the committed path).
    Writes,
    /// 2: the CPU reads it (the readback heap's case on the committed path).
    Reads,
}

/// What the header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceObject {
    /// A buffer, with its memory.
    Buffer {
        range: GameRange,
        arena: Arena,
        cpu: CpuAccess,
        /// It owns its memory. A buffer made over an address its creator held does not.
        owning: bool,
    },
    /// A texture: only its address. Its shape and size come from the caller.
    Texture { address: GameAddress },
}

/// Why a header could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undecoded {
    /// The copy is too short.
    Short(ShortRead),
    /// A buffer that holds a constant-buffer slot (bit 2 of `+0xe`).
    FlaggedBuffer,
    /// A value E3 does not name.
    Unnamed {
        /// The field's offset in the header.
        offset: usize,
        /// The value read.
        value: u64,
    },
    /// A buffer of no bytes, or one whose end is past the last address.
    BadRange { address: GameAddress, size: u64 },
}

impl From<ShortRead> for Undecoded {
    fn from(short: ShortRead) -> Self {
        Self::Short(short)
    }
}

impl fmt::Display for Undecoded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short(short) => write!(f, "{short}"),
            Self::FlaggedBuffer => write!(f, "a buffer that holds a constant-buffer slot"),
            Self::Unnamed { offset, value } => {
                write!(f, "value {value:#x} at {offset:#x} is not named")
            }
            Self::BadRange { address, size } => {
                write!(f, "a buffer of {size:#x} bytes at {:#x}", address.0)
            }
        }
    }
}

impl std::error::Error for Undecoded {}

/// Bit 2 of the flags: the buffer holds a constant-buffer slot.
const FLAG_CONSTANT_SLOT: u16 = 1 << 2;
/// Bit 9 of the flags: a buffer.
const FLAG_BUFFER: u16 = 1 << 9;
/// The flags of a plain buffer.
const BUFFER: u16 = 0x100;
/// Bit 2 of the pool byte: the allocator gave the memory.
const POOL_OWNED: u8 = 1 << 2;

/// Decodes a copy of the header, read from the object's address with [`Layout::size`] bytes.
pub fn decode(header: Reader<'_>, layout: &Layout) -> Result<ResourceObject, Undecoded> {
    let flags = header.u16(layout.flags)?;
    let address = GameAddress(header.u64(layout.address)?);
    if flags & !FLAG_CONSTANT_SLOT != BUFFER && flags & FLAG_BUFFER == 0 {
        return Ok(ResourceObject::Texture { address });
    }
    if flags & FLAG_CONSTANT_SLOT != 0 {
        return Err(Undecoded::FlaggedBuffer);
    }
    let pool = header.u8(layout.pool)?;
    let cpu = match (pool >> 3) & 3 {
        0 => CpuAccess::None,
        1 => CpuAccess::Writes,
        2 => CpuAccess::Reads,
        value => {
            return Err(Undecoded::Unnamed {
                offset: layout.pool,
                value: u64::from(value),
            });
        }
    };
    let arena = if pool & 3 < 2 {
        Arena::Garlic
    } else {
        Arena::Onion
    };
    let stride = header.u16(layout.stride)?;
    if stride >> 12 != 0 {
        return Err(Undecoded::Unnamed {
            offset: layout.stride,
            value: u64::from(stride),
        });
    }
    let size = u64::from(header.u32(layout.count)?) * u64::from(stride);
    let range = GameRange::new(address, size).ok_or(Undecoded::BadRange { address, size })?;
    Ok(ResourceObject::Buffer {
        range,
        arena,
        cpu,
        owning: pool & POOL_OWNED != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Layout = Layout::V1_0_2_1;

    /// A header with these fields, the rest zero.
    fn header(flags: u16, pool: u8, count: u32, stride: u16, address: u64) -> Vec<u8> {
        let mut h = vec![0u8; L.size];
        h[L.flags..L.flags + 2].copy_from_slice(&flags.to_le_bytes());
        h[L.pool] = pool;
        h[L.count..L.count + 4].copy_from_slice(&count.to_le_bytes());
        h[L.stride..L.stride + 2].copy_from_slice(&stride.to_le_bytes());
        h[L.address..L.address + 8].copy_from_slice(&address.to_le_bytes());
        h
    }

    #[test]
    fn a_buffer_gives_its_range_arena_and_owner() {
        let h = header(BUFFER, POOL_OWNED | 2, 64, 16, 0x1_0000_0000);
        assert_eq!(
            decode(Reader::new(&h), &L),
            Ok(ResourceObject::Buffer {
                range: GameRange::new(GameAddress(0x1_0000_0000), 1024).unwrap(),
                arena: Arena::Onion,
                cpu: CpuAccess::None,
                owning: true,
            })
        );
        // Bit 9 makes a buffer too; over a held address it owns nothing.
        let h = header(FLAG_BUFFER | 1, 1 | (2 << 3), 4, 0xfff, 0x2000);
        assert_eq!(
            decode(Reader::new(&h), &L),
            Ok(ResourceObject::Buffer {
                range: GameRange::new(GameAddress(0x2000), 4 * 0xfff).unwrap(),
                arena: Arena::Garlic,
                cpu: CpuAccess::Reads,
                owning: false,
            })
        );
    }

    #[test]
    fn a_texture_gives_only_its_address() {
        // Its pool bits are not read, whatever they hold.
        let h = header(0x40, 0xff, 0, 0xffff, 0x3000);
        assert_eq!(
            decode(Reader::new(&h), &L),
            Ok(ResourceObject::Texture {
                address: GameAddress(0x3000)
            })
        );
    }

    #[test]
    fn a_flagged_buffer_and_an_unnamed_value_are_errors() {
        for flags in [
            FLAG_BUFFER | FLAG_CONSTANT_SLOT,
            BUFFER | FLAG_CONSTANT_SLOT,
        ] {
            let flagged = header(flags, 0, 1, 16, 0x1000);
            assert_eq!(
                decode(Reader::new(&flagged), &L),
                Err(Undecoded::FlaggedBuffer)
            );
        }
        let class_3 = header(BUFFER, 3 << 3, 1, 16, 0x1000);
        assert_eq!(
            decode(Reader::new(&class_3), &L),
            Err(Undecoded::Unnamed {
                offset: L.pool,
                value: 3
            })
        );
        let wide_stride = header(BUFFER, 0, 1, 0x1010, 0x1000);
        assert_eq!(
            decode(Reader::new(&wide_stride), &L),
            Err(Undecoded::Unnamed {
                offset: L.stride,
                value: 0x1010
            })
        );
    }

    #[test]
    fn a_buffer_with_no_bytes_or_past_the_end_is_an_error() {
        let empty = header(BUFFER, 0, 0, 16, 0x1000);
        assert_eq!(
            decode(Reader::new(&empty), &L),
            Err(Undecoded::BadRange {
                address: GameAddress(0x1000),
                size: 0
            })
        );
        let past = header(BUFFER, 0, 2, 16, u64::MAX - 8);
        assert!(matches!(
            decode(Reader::new(&past), &L),
            Err(Undecoded::BadRange { .. })
        ));
    }

    #[test]
    fn a_short_copy_is_an_error_never_a_default() {
        let h = header(BUFFER, 0, 1, 16, 0x1000);
        assert!(matches!(
            decode(Reader::new(&h[..L.address]), &L),
            Err(Undecoded::Short(_))
        ));
    }
}
