//! Player to server: what the player held for the last few ticks (so one lost packet costs
//! nothing), the acts the server hasn't confirmed (so each arrives, and is done once), and which
//! snapshots the player has.

use crate::record::{self, MAX_FIELDS, Record};
use crate::{BitReader, BitWriter, DecodeError, KIND_BITS, KIND_INPUT};

/// Ticks of input in a packet: the newest and the ones before it.
pub const MAX_TICKS: usize = 8;
/// Acts in a packet.
pub const MAX_ACTS: usize = 8;
const BACK_BITS: u32 = 7;

/// An act with its number and the tick it was done at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stamped<A> {
    pub seq: u16,
    pub tick: u32,
    pub act: A,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputPacket<I, A> {
    /// What the player has: the stream, the newest datagram and the 32 before it (`ack`).
    pub ack: (u8, u16, u32),
    /// The player's clock (ms, wrapping), echoed back to time the round trip.
    pub time_ms: u16,
    /// The tick of `inputs[0]`; `inputs[i]` is for `i` ticks before it.
    pub tick: u32,
    pub inputs: [I; MAX_TICKS],
    /// None in a packet that only says what the player has: a page whose frames have stopped
    /// (a tab out of view) made no input, and sends none it did not.
    pub n_inputs: usize,
    /// Oldest first, numbered in a row.
    pub acts: [Stamped<A>; MAX_ACTS],
    pub n_acts: usize,
}

impl<I: Record, A: Record> Default for InputPacket<I, A> {
    fn default() -> Self {
        Self {
            ack: (0, 0, 0),
            time_ms: 0,
            tick: 0,
            inputs: [I::default(); MAX_TICKS],
            n_inputs: 0,
            acts: [Stamped::default(); MAX_ACTS],
            n_acts: 0,
        }
    }
}

impl<I: Record, A: Record> InputPacket<I, A> {
    /// What a player sends has no `float` field, or this does not compile. Every other kind comes
    /// off the wire inside its own bounds whatever bits were sent; a float is whatever the page
    /// put there: not-a-number, infinity, 1e38. A `range` has up to 32 bits for what must be fine.
    ///
    /// ```compile_fail
    /// netkit_wire::record! { struct Stick { x: range(-1.0, 1.0, 8), speed: float } }
    /// let _ = netkit_wire::input::InputPacket::<Stick, ()>::decode(&[]);
    /// ```
    /// ```compile_fail
    /// netkit_wire::record! { struct Throw { power: float } }
    /// let _ = netkit_wire::input::InputPacket::<(), Throw>::decode(&[]);
    /// ```
    /// ```compile_fail
    /// netkit_wire::record! { struct Stick { speed: float } }
    /// let p = netkit_wire::input::InputPacket::<Stick, ()> { n_inputs: 1, ..Default::default() };
    /// let _ = p.encode(&mut [0; 64]);
    /// ```
    ///
    /// Each of those with a `range` where its `float` was, and nothing else changed, does (so it
    /// is the float they are refused for), and a record that goes the other way keeps its floats:
    ///
    /// ```
    /// netkit_wire::record! { struct Stick { x: range(-1.0, 1.0, 8), speed: range(0.0, 40.0, 32) } }
    /// let _ = netkit_wire::input::InputPacket::<Stick, ()>::decode(&[]);
    /// ```
    /// ```
    /// netkit_wire::record! { struct Throw { power: range(0.0, 1.0, 12) } }
    /// let _ = netkit_wire::input::InputPacket::<(), Throw>::decode(&[]);
    /// ```
    /// ```
    /// netkit_wire::record! { struct Stick { speed: range(0.0, 40.0, 32) } }
    /// let p = netkit_wire::input::InputPacket::<Stick, ()> { n_inputs: 1, ..Default::default() };
    /// let _ = p.encode(&mut [0; 64]);
    /// ```
    /// ```
    /// netkit_wire::record! { struct Me { x: float } }
    /// use netkit_wire::Record;
    /// assert_eq!(Me { x: 0.1 }.crossed().x, 0.1);
    /// ```
    pub const BOUNDED: () = {
        if let Some(why) = Self::REFUSED {
            panic!("{}", why);
        }
    };

    /// Why [`BOUNDED`](Self::BOUNDED) stops the build, if it does: the input's first float, or
    /// else the act's. Here to be read where a test can, as a build that stops can't be.
    pub const REFUSED: Option<&'static str> = record::first(&[I::FLOAT, A::FLOAT]);

    /// Into `buf`: the bytes written, or `None` if it doesn't fit or isn't well made.
    pub fn encode(&self, buf: &mut [u8]) -> Option<usize> {
        let () = Self::BOUNDED;
        if self.n_inputs > MAX_TICKS || self.n_acts > MAX_ACTS {
            return None;
        }
        let mut w = BitWriter::new(buf);
        w.write_bits(KIND_INPUT, KIND_BITS);
        w.write_u8(self.ack.0);
        w.write_u16(self.ack.1);
        w.write_u32(self.ack.2);
        w.write_u16(self.time_ms);
        w.write_u32(self.tick);
        w.write_bits(self.n_inputs as u32, 4);
        // Each against the one after it: held keys cost a bit a tick.
        let mut base = [0; MAX_FIELDS];
        for i in &self.inputs[..self.n_inputs] {
            let cur = record::pack(i);
            record::write::<I>(&mut w, &cur, &base);
            base = cur;
        }
        w.write_bits(self.n_acts as u32, 4);
        let acts = &self.acts[..self.n_acts];
        if let Some(first) = acts.first() {
            w.write_u16(first.seq);
            for (k, a) in acts.iter().enumerate() {
                if a.seq != first.seq.wrapping_add(k as u16) {
                    return None;
                }
                // One done long ago and still unconfirmed says it is as old as can be said.
                w.write_bits(self.tick.saturating_sub(a.tick).min((1 << BACK_BITS) - 1), BACK_BITS);
                record::write::<A>(&mut w, &record::pack(&a.act), &[0; MAX_FIELDS]);
            }
        }
        (!w.overflowed()).then(|| w.bytes_written())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let () = Self::BOUNDED;
        let mut r = BitReader::new(bytes);
        if r.read_bits(KIND_BITS) != KIND_INPUT {
            return Err(DecodeError::WrongKind);
        }
        let mut p = Self {
            ack: (r.read_u8(), r.read_u16(), r.read_u32()),
            time_ms: r.read_u16(),
            tick: r.read_u32(),
            n_inputs: r.read_bits(4) as usize,
            ..Self::default()
        };
        if p.n_inputs > MAX_TICKS {
            return Err(DecodeError::Invalid);
        }
        let mut base = [0; MAX_FIELDS];
        for i in &mut p.inputs[..p.n_inputs] {
            base = record::read::<I>(&mut r, &base)?;
            *i = I::from_words(&base);
        }
        p.n_acts = r.read_bits(4) as usize;
        if p.n_acts > MAX_ACTS {
            return Err(DecodeError::Invalid);
        }
        if p.n_acts > 0 {
            let first = r.read_u16();
            for k in 0..p.n_acts {
                let tick = p.tick.saturating_sub(r.read_bits(BACK_BITS));
                let act = A::from_words(&record::read::<A>(&mut r, &[0; MAX_FIELDS])?);
                p.acts[k] = Stamped { seq: first.wrapping_add(k as u16), tick, act };
            }
        }
        if r.overflowed() { Err(DecodeError::Truncated) } else { Ok(p) }
    }
}

#[cfg(test)]
mod tests {
    crate::record! { struct Grip { x: range(-1.0, 1.0, 8), down: flag } }
    crate::record! { struct Done { what: bits(4), turn: angle(8), by: int(6) } }
    crate::record! { struct Sway { x: range(-1.0, 1.0, 8), speed: float } }
    crate::record! { struct Lob { power: float } }

    #[test]
    fn a_float_in_what_a_player_sends_is_refused_by_name_and_nothing_else_is() {
        let why = |s: Option<&'static str>| s.map(|s| s.split(' ').next().unwrap());
        assert_eq!(InputPacket::<Grip, Done>::REFUSED, None);
        assert_eq!(InputPacket::<(), ()>::REFUSED, None);
        assert_eq!(why(InputPacket::<Sway, Done>::REFUSED), Some("`Sway.speed`"));
        assert_eq!(why(InputPacket::<Grip, Lob>::REFUSED), Some("`Lob.power`"));
        assert_eq!(why(InputPacket::<Sway, Lob>::REFUSED), Some("`Sway.speed`"));
        // And what is not refused is what is checked where it is sent and where it arrives.
        let () = InputPacket::<Grip, Done>::BOUNDED;
    }

    use super::*;

    crate::record! { struct Held { turn: range(-1.0, 1.0, 8), fire: flag } }
    crate::record! { struct Buy { item: bits(6) } }

    fn packet() -> InputPacket<Held, Buy> {
        let mut p =
            InputPacket { ack: (3, 0xBEEF, 0xF0F0_0F0F), time_ms: 4321, tick: 900, ..Default::default() };
        p.n_inputs = MAX_TICKS;
        for (k, i) in p.inputs.iter_mut().enumerate() {
            *i = Held { turn: 0.0, fire: k < 2 };
        }
        p.n_acts = 2;
        p.acts[0] = Stamped { seq: u16::MAX, tick: 895, act: Buy { item: 9 } };
        p.acts[1] = Stamped { seq: 0, tick: 900, act: Buy { item: 1 } };
        p
    }

    #[test]
    fn a_packet_round_trips_and_is_small() {
        let p = packet();
        let mut buf = [0u8; 256];
        let n = p.encode(&mut buf).unwrap();
        assert_eq!(InputPacket::decode(&buf[..n]).unwrap(), p);
        assert!(n < 32, "{n} bytes");
    }

    #[test]
    fn a_packet_with_no_input_says_what_the_player_has_and_what_they_did() {
        let mut p = packet();
        p.n_inputs = 0;
        p.inputs = Default::default();
        let mut buf = [0u8; 256];
        let n = p.encode(&mut buf).unwrap();
        assert_eq!(InputPacket::decode(&buf[..n]).unwrap(), p);
        p.n_acts = 0;
        p.acts = Default::default();
        let n = p.encode(&mut buf).unwrap();
        assert_eq!(InputPacket::decode(&buf[..n]).unwrap(), p);
        assert!(n <= 15, "{n} bytes");
        // More inputs than a packet has is not one of ours.
        p.n_inputs = MAX_TICKS + 1;
        assert_eq!(p.encode(&mut buf), None);
    }

    #[test]
    fn cut_or_hostile_bytes_are_refused_without_a_panic() {
        let mut buf = [0u8; 256];
        let n = packet().encode(&mut buf).unwrap();
        for cut in 0..n {
            assert!(InputPacket::<Grip, Buy>::decode(&buf[..cut]).is_err(), "cut at {cut}");
        }
        let mut x = 1u32;
        for _ in 0..20_000 {
            let mut junk = [0u8; 40];
            for b in &mut junk {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = (x >> 24) as u8;
            }
            let _ = InputPacket::<Grip, Buy>::decode(&junk);
        }
    }
}
