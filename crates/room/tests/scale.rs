//! What a tick costs a room by how many entity numbers its game may use: the things that exist
//! are the same few, and the numbers nobody has should cost nothing. Printed.

use std::time::Instant;

use netkit_room::Room;
use netkit_sim::math::{cos, sin};
use netkit_sim::wire::BitReader;
use netkit_sim::wire::input::InputPacket;
use netkit_sim::wire::snapshot::Header;
use netkit_sim::{Events, Game, View, record};

record! { struct Mover { x: range(-50.0, 50.0, 14), y: range(-50.0, 50.0, 14), facing: angle(8), hue: bits(5), score: int(12) } }

/// Forty-eight things among `MAX` numbers, spread over all of them; everyone sees them all.
/// Half move every tick and half lie still.
struct Field<const MAX: usize>(u32);

const THINGS: usize = 48;

impl<const MAX: usize> Field<MAX> {
    fn thing(&self, k: usize) -> Mover {
        let a = if k.is_multiple_of(2) { self.0 as f32 * 0.03 } else { 0.0 } + k as f32;
        Mover { x: 40.0 * cos(a), y: 40.0 * sin(a * 0.7), facing: a, hue: k as u32 % 32, score: k as i32 }
    }
}

impl<const MAX: usize> Game for Field<MAX> {
    const NAME: &'static str = "field";
    const SEATS: usize = 8;
    const MAX_ENTITIES: usize = MAX;
    type Input = ();
    type Act = ();
    type Me = ();
    type Entity = Mover;
    type Event = ();

    fn new(_: u64) -> Self {
        Field(0)
    }
    fn step(&mut self, _: &[()], _: &mut Events<()>) {
        self.0 += 1;
    }
    fn view(&self, _: usize, see: &mut View<'_, Mover>) {
        (0..THINGS).for_each(|k| see.put(k * (MAX / THINGS), &self.thing(k)));
    }
    fn me(&self, _: usize) {}
    fn hash(&self) -> u64 {
        u64::from(self.0)
    }
}

/// A tick of a full room, step and datagrams, in microseconds: the least of a few runs of the
/// middle one of `ticks`. Every datagram is acked at once, so records go as changes. And every
/// byte sent, hashed: what goes on the wire, to hold a change here to changing none of it.
fn tick_us<const MAX: usize>(ticks: u32) -> (f64, u64, u64) {
    let mut best = f64::INFINITY;
    let (mut bytes, mut hash) = (0, 0);
    for _ in 0..15 {
        let mut room = Room::<Field<MAX>>::new(1, false);
        (0..8).for_each(|_| _ = room.join().unwrap());
        let mut acks = [(0u8, 0u16, 0u32); 8];
        let mut took = Vec::with_capacity(ticks as usize);
        hash = 0xcbf2_9ce4_8422_2325u64;
        for t in 1..=ticks {
            for (seat, ack) in acks.iter().enumerate() {
                let p = InputPacket::<(), ()> { ack: *ack, tick: t, ..Default::default() };
                let mut buf = [0; 64];
                let n = p.encode(&mut buf).unwrap();
                room.receive(seat, &buf[..n], 0).unwrap();
            }
            let from = Instant::now();
            room.step();
            room.send(0, &mut |seat, b| {
                let h = Header::read(&mut BitReader::new(b)).unwrap();
                acks[seat] = (h.stream, h.seq, u32::MAX);
                for byte in b {
                    hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
                }
            });
            took.push(from.elapsed().as_secs_f64() * 1e6);
        }
        took.sort_by(f64::total_cmp);
        best = best.min(took[took.len() / 2]);
        bytes = room.stats().bytes;
    }
    (best, bytes, hash)
}

#[test]
fn a_tick_costs_what_exists_not_what_could() {
    println!("8 seats, 48 things, by MAX_ENTITIES: a tick (us), bytes sent in 300 ticks, and their hash");
    let (small, bytes, hash) = tick_us::<64>(300);
    println!("    64: {small:8.1} {bytes} {hash:016x}");
    let (mid, bytes, hash) = tick_us::<1024>(300);
    println!("  1024: {mid:8.1} {bytes} {hash:016x}");
    let (big, bytes, hash) = tick_us::<16384>(300);
    println!(" 16384: {big:8.1} {bytes} {hash:016x}");
    // (It was eleven times the small one's when every number was asked about for every seat.)
    assert!(mid < 2.0 * small && big < 3.0 * small, "{small:.1} {mid:.1} {big:.1}");
}
