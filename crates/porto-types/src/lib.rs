//! The types that the native engine's crates share (plan steps N2 to N9): game addresses,
//! resources, command lists, contexts, queues and fence values. No graphics API type enters
//! this crate (porto ADR 0037).

#![forbid(unsafe_code)]

/// An address in the game's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GameAddress(pub u64);

/// A range of the game's memory. It is never empty, and its end fits in an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GameRange {
    start: GameAddress,
    end: GameAddress,
}

impl GameRange {
    /// `None` if `size` is 0 or the range runs past the last address.
    pub fn new(start: GameAddress, size: u64) -> Option<Self> {
        let end = GameAddress(start.0.checked_add(size)?);
        (size > 0).then_some(Self { start, end })
    }

    pub fn start(self) -> GameAddress {
        self.start
    }

    /// The first address after the range.
    pub fn end(self) -> GameAddress {
        self.end
    }
}

/// A resource of the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(pub u64);

/// Tells apart the resources that had the same [`ResourceId`]. It only goes up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(pub u64);

/// One recording of a command list. The game reuses its list objects, so the address of one
/// is not an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ListId(pub u64);

/// A context of the engine, which records command lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContextId(pub u64);

/// A queue of the card. The game's own timelines are not queues of the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QueueId(pub u32);

/// A value of one queue's fence. Values of two queues are never compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FenceValue(pub u64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_never_empty_and_never_wraps() {
        let range = GameRange::new(GameAddress(0x1000), 0x10).unwrap();
        assert_eq!(
            (range.start(), range.end()),
            (GameAddress(0x1000), GameAddress(0x1010))
        );
        assert_eq!(GameRange::new(GameAddress(0x1000), 0), None);
        assert_eq!(GameRange::new(GameAddress(u64::MAX), 1), None);
    }
}
