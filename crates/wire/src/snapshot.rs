//! Server to player: the front of a snapshot datagram. What follows it (`netkit-room`'s `send`,
//! `netkit-client`'s `receive`): the player's own state, runs of
//! events until an empty one, then entities until a zero bit.

use crate::{BitReader, BitWriter, DecodeError, KIND_BITS, KIND_SNAPSHOT};

/// Records of an entity each side keeps to code changes against: two on each of four levels.
/// Level 0 has the newest two, level 1 the newest two whose number divides by 4, then by 16, by
/// 64. So the record an ack confirms is still kept when the ack is late, on a level whose
/// records come further apart than the ack takes: always, while that is 64 records or fewer (two
/// seconds of a thing that changes every tick at 30 Hz), some of the time up to 128, and past
/// that there is nothing to go against and a record goes whole. Eight records whatever the lag.
pub const KEPT: u32 = 2 * LEVELS;
pub const LEVELS: u32 = 4;
/// Bits that say which kept record a change is against: its slot.
pub const SLOT_BITS: u32 = 3;
/// The most bits a record's place takes ([`Place::write`]).
pub const PLACE_BITS: u32 = 4;

/// Where a record is kept, on both sides alike: the highest level its number puts it on, and
/// which of that level's two slots. (On every level below it has the even slot: its number
/// divides by 4 there.) It crosses in 2 bits for three records in four.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub level: u32,
    pub odd: bool,
}

impl Place {
    /// Of an entity's record number `n`, counted from 0.
    pub const fn of(n: u32) -> Self {
        let by_fours = n.trailing_zeros() / 2;
        let level = if by_fours < LEVELS - 1 { by_fours } else { LEVELS - 1 };
        Place { level, odd: (n >> (2 * level)) & 1 == 1 }
    }

    /// The slots it is kept in, lowest level first: the last is its own.
    pub fn slots(self) -> impl Iterator<Item = usize> {
        (0..=self.level).map(move |j| (2 * j + u32::from(j == self.level && self.odd)) as usize)
    }

    /// The level as that many ones and a zero (none after the last level's), then the slot.
    pub fn write(self, w: &mut BitWriter<'_>) {
        for j in 0..LEVELS - 1 {
            w.write_bool(j < self.level);
            if j >= self.level {
                break;
            }
        }
        w.write_bool(self.odd);
    }

    pub fn read(r: &mut BitReader<'_>) -> Self {
        let mut level = 0;
        while level < LEVELS - 1 && r.read_bool() {
            level += 1;
        }
        Place { level, odd: r.read_bool() }
    }
}

/// The number of the record in `slot` once `count` records have been sent (`None`: none yet).
pub const fn kept_number(count: u32, slot: usize) -> Option<u32> {
    let (level, odd) = (slot as u32 / 2, slot as u32 % 2);
    if count == 0 {
        return None;
    }
    // The newest whose number divides by this level's step, or the one before it.
    let newest = (count - 1) >> (2 * level);
    if newest % 2 == odd {
        Some(newest << (2 * level))
    } else if newest > 0 {
        Some((newest - 1) << (2 * level))
    } else {
        None
    }
}

/// Ticks of the player's own states kept, and the bits that say which one a change is against.
pub const ME_KEPT: u32 = 64;
pub const ME_BACK_BITS: u32 = 6;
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
    /// The bits it is written in.
    pub const BITS: usize = 112;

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
        let mut w = BitWriter::new(&mut buf);
        h.write(&mut w);
        assert_eq!(w.bits_written(), Header::BITS);
        assert_eq!(Header::read(&mut BitReader::new(&buf)), Ok(h));
        assert_eq!((id_bits(2), id_bits(256), id_bits(257)), (1, 8, 9));
    }

    #[test]
    fn a_record_is_kept_where_both_sides_look_for_it() {
        // What each slot holds, by the rule alone: the record last put there.
        let mut held = [None; KEPT as usize];
        for n in 0..1_000u32 {
            for (slot, held) in held.iter().enumerate() {
                assert_eq!(kept_number(n, slot), *held, "{n} records, slot {slot}");
            }
            let place = Place::of(n);
            let mut buf = [0u8; 4];
            let mut w = BitWriter::new(&mut buf);
            place.write(&mut w);
            assert!(w.bits_written() <= PLACE_BITS as usize);
            assert_eq!(Place::read(&mut BitReader::new(&buf)), place);
            place.slots().for_each(|slot| held[slot] = Some(n));
            // The newest two are always kept, and one as old as each level reaches.
            assert!(held.contains(&Some(n)) && (n == 0 || held.contains(&Some(n - 1))));
        }
        for (level, step) in [(1, 4), (2, 16), (3, 64)] {
            let oldest = held[2 * level].min(held[2 * level + 1]).unwrap();
            assert_eq!((oldest % step, (999 - oldest) / step), (0, 1), "level {level}");
        }
    }
}
