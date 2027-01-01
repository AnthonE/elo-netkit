//! Nothing a room drops, puts off or cannot use goes without a count. Each count here moves when
//! its cause is provoked, and only then. (That an honest match moves none of them, on a clean
//! line and on a bad one, is in `netcode.rs`; events dropped, gaps and acts put off have tests of
//! their own in `events.rs` and `acts.rs`.)

use netkit_room::toy::{Pick, Push, SEATS, Thing, Toy};
use netkit_room::{Room, Stats};
use netkit_sim::wire::input::{InputPacket, Stamped};
use netkit_sim::{Events, Game, View, Who, record};

/// A packet of one input for `tick`, and acts numbered `acts`.
fn packet(tick: u32, acts: &[u16]) -> Vec<u8> {
    let mut p = InputPacket::<Push, Pick> { tick, n_inputs: 1, n_acts: acts.len(), ..Default::default() };
    for (k, seq) in acts.iter().enumerate() {
        p.acts[k] = Stamped { seq: *seq, tick, act: Pick { what: 1 } };
    }
    let mut buf = [0; 256];
    let n = p.encode(&mut buf).unwrap();
    buf[..n].to_vec()
}

/// A room at tick 100 with one player in it, and their seat.
fn room() -> (Room<Toy>, usize) {
    let mut room = Room::<Toy>::new(1, false);
    let seat = room.join().unwrap();
    (0..100).for_each(|_| room.step());
    (room, seat)
}

fn counted(s: &Stats) -> (u64, u64, u64, u64) {
    (s.malformed, s.inputs_late, s.inputs_ahead, s.acts_out_of_window)
}

#[test]
fn a_packet_in_time_moves_nothing_and_each_that_is_not_moves_its_own_count() {
    let (mut room, seat) = room();
    // In time: for the tick about to be stepped, or a few ahead, with the act that is next.
    room.receive(seat, &packet(101, &[]), 0).unwrap();
    room.receive(seat, &packet(110, &[0]), 0).unwrap();
    assert_eq!(counted(room.stats()), (0, 0, 0, 0));
    // Not a packet.
    assert!(room.receive(seat, &[0xFF; 3], 0).is_err());
    assert_eq!(counted(room.stats()), (1, 0, 0, 0));
    // For a tick already stepped: its input is of no use (what else it carries still is).
    room.receive(seat, &packet(100, &[]), 0).unwrap();
    assert_eq!(counted(room.stats()), (1, 1, 0, 0));
    // For a tick seconds ahead: not kept, where it would push out a nearer one.
    room.receive(seat, &packet(100 + 400, &[]), 0).unwrap();
    assert_eq!(counted(room.stats()), (1, 1, 1, 0));
    // Acts numbered past all a page holds: two not kept. One done already, sent until its page
    // knows, is nothing to count.
    room.step();
    room.step();
    room.receive(seat, &packet(103, &[40, 41]), 0).unwrap();
    assert_eq!(counted(room.stats()), (1, 1, 1, 2));
    (0..20).for_each(|_| room.step());
    assert_eq!(room.game().picks, 1, "the act in its window was done");
    room.receive(seat, &packet(123, &[0]), 0).unwrap();
    assert_eq!(counted(room.stats()), (1, 1, 1, 2));
}

record! { pub struct Told { n: bits(32), m: bits(32) } }

/// The toy with every walker in sight of every other and jumping about, and `LOUD` events a tick:
/// more than a tick's datagrams carry.
struct Crowd<const LOUD: u32>(Toy);

impl<const LOUD: u32> Game for Crowd<LOUD> {
    const NAME: &'static str = "crowd";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = 2_000;
    type Input = Push;
    type Act = Pick;
    type Me = netkit_room::toy::Me;
    type Entity = Thing;
    type Event = Told;

    fn new(seed: u64) -> Self {
        Self(Toy::new(seed))
    }
    fn join(&mut self, seat: usize, who: Who) {
        self.0.join(seat, who);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Told>) {
        self.0.step(inputs, &mut Events::with_room_for(0));
        (0..LOUD).for_each(|n| events.all(Told { n, m: !n }));
    }
    fn view(&self, _: usize, see: &mut View<'_, Thing>) {
        // Two thousand things, every one somewhere else each tick.
        let t = self.0.hash() as u32;
        for k in 0..Self::MAX_ENTITIES {
            let at = (k as u32).wrapping_mul(2_654_435_761).wrapping_add(t) % 10_000;
            see.put(k, &Thing { x: at as f32 / 100.0 - 50.0, y: 0.0, kind: 2, tag: at });
        }
    }
    fn me(&self, seat: usize) -> netkit_room::toy::Me {
        self.0.me(seat)
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

/// A room of `G` with one player who answers nothing, after `ticks` of it.
fn unanswered<G: Game>(ticks: u32) -> Stats {
    let mut room = Room::<G>::new(1, true);
    room.join().unwrap();
    for t in 0..ticks {
        room.step();
        room.send(u64::from(t) * 33_333, &mut |_, _| {});
    }
    *room.stats()
}

#[test]
fn what_has_no_room_in_its_tick_waits_for_the_next_and_is_counted() {
    // Two thousand things that all moved do not fit in three datagrams: the rest wait.
    let s = unanswered::<Crowd<0>>(10);
    assert_eq!(s.datagrams, 30, "all three datagrams of each tick went");
    assert!(s.records_held > 10 * 1_000, "{s:?}");
    assert_eq!(s.events_held, 0);
    // Three hundred events a tick of 64 bits each do not fit in one: the rest wait.
    let s = unanswered::<Crowd<300>>(3);
    assert!(s.events_held > 300, "{s:?}");
    // And nothing was dropped for waiting: that is another count, and stays where it was.
    assert_eq!(s.events_dropped, 0);
}
