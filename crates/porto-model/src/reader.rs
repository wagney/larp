//! The checked byte reader that the decoders of this crate use. A read past the end of the
//! bytes is an error, never a default value.

use std::fmt;

/// Bytes of the game's state, read at an offset, little-endian.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a>(&'a [u8]);

/// A read past the end of the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortRead {
    pub offset: usize,
    pub size: usize,
    /// How many bytes there were.
    pub available: usize,
}

impl fmt::Display for ShortRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            offset,
            size,
            available,
        } = self;
        write!(
            f,
            "{size} bytes at offset {offset:#x} are past the end ({available:#x} bytes)"
        )
    }
}

impl std::error::Error for ShortRead {}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub fn bytes<const N: usize>(&self, offset: usize) -> Result<[u8; N], ShortRead> {
        self.0
            .get(offset..)
            .and_then(|rest| rest.first_chunk())
            .copied()
            .ok_or(ShortRead {
                offset,
                size: N,
                available: self.0.len(),
            })
    }

    pub fn u8(&self, offset: usize) -> Result<u8, ShortRead> {
        self.bytes(offset).map(u8::from_le_bytes)
    }

    pub fn u16(&self, offset: usize) -> Result<u16, ShortRead> {
        self.bytes(offset).map(u16::from_le_bytes)
    }

    pub fn u32(&self, offset: usize) -> Result<u32, ShortRead> {
        self.bytes(offset).map(u32::from_le_bytes)
    }

    pub fn u64(&self, offset: usize) -> Result<u64, ShortRead> {
        self.bytes(offset).map(u64::from_le_bytes)
    }

    pub fn f32(&self, offset: usize) -> Result<f32, ShortRead> {
        self.bytes(offset).map(f32::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_little_endian_up_to_the_last_byte() {
        let reader = Reader::new(&[0xff, 1, 2, 3, 4]);
        assert_eq!(reader.u32(1), Ok(0x0403_0201));
        assert_eq!(
            reader.u32(2),
            Err(ShortRead {
                offset: 2,
                size: 4,
                available: 5
            })
        );
        assert!(reader.u8(5).is_err());
        assert!(reader.u64(usize::MAX).is_err());
    }
}
