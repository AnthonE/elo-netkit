//! Server to player: the front of a snapshot datagram. What follows it (`netkit-room`'s `send`,
//! `netkit-client`'s `receive`): the player's own state, runs of
//! events until an empty one, then entities until a zero bit.

use crate::{BitReader, BitWriter, DecodeError, KIND_BITS, KIND_SNAPSHOT};

/// Records of an entity each side keeps to code changes against.
pub const KEPT: u32 = 8;
/// Bits of a record's number (which of an entity's records it is, wrapping).
pub const COUNT_BITS: u32 = 4;
/// Ticks of the player's own states kept, and the bits that say which one a change is against.
pub const ME_KEPT: u32 = 32;
pub const ME_BACK_BITS: u32 = 5;
/// Events are numbered as they are told to a player, and go in runs: a count, the first one's
/// number, then each one's age in ticks, whether it is a gap, and the gap's size or the event. A
/// count of zero ends the runs.
pub const MAX_EVENTS: usize = 255;
pub const EVENT_COUNT_BITS: u32 = 8;
pub const EVENT_BACK_BITS: u32 = 8;
/// Events a player may have waiting, so how far past the next one wanted a number can be: what
/// the room keeps for each, and what a page keeps to put them back in order. (It divides 65,536,
/// as the numbers wrap there.)
pub const EVENT_WINDOW: usize = 1024;
/// Bits of a gap's size: how many events there was no room to keep. More is said as the most.
pub const EVENT_GAP_BITS: u32 = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub tick: u32,
    pub seq: u16,
    pub stream: u8,
    /// The next act expected; every one before it is done.
    pub act_next: u16,
    /// Ticks of the player's input in hand: what their clock steers on.
    pub depth: u8,
    /// Of the last 30 ticks, how many had no input in time.
    pub missed: u8,
    /// The newest input packet's clock, and how long it was held before this answer.
    pub time_echo: u16,
    pub hold_ms: u16,
    /// The player's own state follows.
    pub has_me: bool,
}

impl Header {
    pub fn write(&self, w: &mut BitWriter<'_>) {
        w.write_bits(KIND_SNAPSHOT, KIND_BITS);
        w.write_u32(self.tick);
        w.write_u16(self.seq);
        w.write_u8(self.stream);
        w.write_u16(self.act_next);
        w.write_bits(u32::from(self.depth.min(63)), 6);
        w.write_bits(u32::from(self.missed.min(31)), 5);
        w.write_u16(self.time_echo);
        w.write_bits(u32::from(self.hold_ms.min(1023)), 10);
        w.write_bool(self.has_me);
    }

    pub fn read(r: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        if r.read_bits(KIND_BITS) != KIND_SNAPSHOT {
            return Err(DecodeError::WrongKind);
        }
        let h = Header {
            tick: r.read_u32(),
            seq: r.read_u16(),
            stream: r.read_u8(),
            act_next: r.read_u16(),
            depth: r.read_bits(6) as u8,
            missed: r.read_bits(5) as u8,
            time_echo: r.read_u16(),
            hold_ms: r.read_bits(10) as u16,
            has_me: r.read_bool(),
        };
        if r.overflowed() { Err(DecodeError::Truncated) } else { Ok(h) }
    }
}

/// Bits an entity's number takes, of `max` entities.
pub const fn id_bits(max: usize) -> u32 {
    if max <= 2 { 1 } else { usize::BITS - (max - 1).leading_zeros() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_round_trips() {
        let h = Header {
            tick: 70_000,
            seq: 9,
            stream: 2,
            act_next: 40_000,
            depth: 3,
            missed: 30,
            time_echo: 65_000,
            hold_ms: 12,
            has_me: true,
        };
        let mut buf = [0u8; 32];
        h.write(&mut BitWriter::new(&mut buf));
        assert_eq!(Header::read(&mut BitReader::new(&buf)), Ok(h));
        assert_eq!((id_bits(2), id_bits(256), id_bits(257)), (1, 8, 9));
    }
}
