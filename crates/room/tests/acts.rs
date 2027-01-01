//! A player's acts are run at a pace: a page that sends them as fast as it can is made to wait its
//! turn and loses none; a page that keeps to the pace never waits, on a good line or after a bad one.

use std::collections::VecDeque;

use netkit_room::toy::{Pick, Push, Toy};
use netkit_room::{OUTBOX, Room};
use netkit_sim::wire::input::{InputPacket, MAX_ACTS, Stamped};
use netkit_sim::{Events, Game, View};

/// Acts numbered `from` on, eight to a datagram, each stamped `tick` and named for its number.
fn send<G: Game<Input = Push, Act = Pick>>(room: &mut Room<G>, seat: usize, tick: u32, from: u16, n: usize) {
    for first in (0..n).step_by(MAX_ACTS) {
        let mut p = InputPacket::<Push, Pick> { tick, n_inputs: 1, ..Default::default() };
        p.n_acts = (n - first).min(MAX_ACTS);
        for k in 0..p.n_acts {
            let seq = from.wrapping_add((first + k) as u16);
            p.acts[k] = Stamped { seq, tick, act: Pick { what: u32::from(seq) } };
        }
        let mut buf = [0; 256];
        let len = p.encode(&mut buf).unwrap();
        room.receive(seat, &buf[..len], 0).unwrap();
    }
}

#[test]
fn a_flood_of_acts_is_paced_and_none_is_lost() {
    let mut room = Room::<Toy>::new(1, false);
    let (loud, _quiet) = (room.join().unwrap(), room.join().unwrap());
    // A second of a page that keeps its window of 32 full, every one due now.
    for t in 1..=30 {
        let before = room.game().picks;
        send(&mut room, loud, t, before as u16, 32);
        room.step();
        assert!(room.game().picks - before <= Toy::ACTS_AT_ONCE, "tick {t}");
    }
    let done = room.game().picks;
    assert!((10..=4 + 10).contains(&done), "{done} in a second");
    assert!(room.stats().acts_deferred > 0);
    // What waited is done all the same, each once and in the order it was numbered.
    let sent = done + 32;
    send(&mut room, loud, 30, done as u16, 32);
    for _ in 0..120 {
        room.step();
        let g = room.game();
        assert_eq!(g.at[loud].picked + 1, g.picks, "in order");
    }
    assert_eq!(room.game().picks, sent, "none was dropped");
}

/// What the pace buys someone else, and no more than that: a listener who answers nothing is
/// owed every event, and has room for [`OUTBOX`] of them. Unpaced, one loud seat filled that in
/// 8 ticks. Paced, it takes one seat over 20 seconds; it is still filled in the end, and sooner
/// by several seats together (a few seconds by 8), and what then finds no room is counted in
/// `events_dropped` and not sent. The pace does not close that: it wants a bound on the events
/// of a step, or on a listener who answers nothing.
#[test]
fn one_loud_seat_takes_many_seconds_not_ticks_to_fill_a_silent_listeners_events() {
    let mut room = Room::<Toy>::new(1, false);
    let (loud, _silent) = (room.join().unwrap(), room.join().unwrap());
    for t in 1..=600 {
        let next = room.game().picks as u16;
        send(&mut room, loud, t, next, 32);
        room.step();
        let most = Toy::ACTS_AT_ONCE + t * Toy::ACTS_A_SECOND / Toy::TICK_HZ;
        assert!(room.game().picks <= most, "tick {t}: an act is an event to everyone here");
    }
    assert!(room.game().picks < OUTBOX as u32);
    assert_eq!(room.stats().events_dropped, 0, "twenty seconds of one page doing its worst");
}

/// A page as ours is: each act stamped with the tick it was made at, at most 32 unconfirmed, the
/// oldest eight sent every tick the line is up until the server has done them.
struct Page {
    made: u16,
    held: VecDeque<(u16, u32)>,
}

impl Page {
    fn tick(&mut self, room: &mut Room<Toy>, seat: usize, t: u32, acts: usize, line_up: bool) {
        for _ in 0..acts {
            if self.held.len() < 32 {
                self.held.push_back((self.made, t));
                self.made += 1;
            }
        }
        if !line_up {
            return;
        }
        self.held.retain(|a| u32::from(a.0) >= room.game().picks);
        let mut p = InputPacket::<Push, Pick> { tick: t, n_inputs: 1, ..Default::default() };
        for (k, &(seq, tick)) in self.held.iter().take(MAX_ACTS).enumerate() {
            p.acts[k] = Stamped { seq, tick, act: Pick { what: u32::from(seq) } };
            p.n_acts = k + 1;
        }
        let mut buf = [0; 256];
        let len = p.encode(&mut buf).unwrap();
        room.receive(seat, &buf[..len], 0).unwrap();
    }
}

#[test]
fn a_player_within_the_pace_is_caught_up_at_once_after_a_gap_on_the_line() {
    // (Acts a second, the gap in ticks.) The last is longer than a page can hold acts for.
    for (rate, gap) in [(10, 30), (6, 60), (10, 90), (10, 150), (3, 300)] {
        let mut room = Room::<Toy>::new(1, false);
        let seat = room.join().unwrap();
        let mut page = Page { made: 0, held: VecDeque::new() };
        let back = 100 + gap;
        for t in 1..=back + 300 {
            let acts = usize::from(t * rate / 30 != (t - 1) * rate / 30);
            page.tick(&mut room, seat, t, acts, !(100..back).contains(&t));
            room.step();
            // Nothing arrives in the gap. Once the line is back, what was held is done as fast as
            // it can be sent, and from then on each act at its own tick again.
            if t < 100 || t >= back + 8 {
                assert_eq!(room.game().picks, u32::from(page.made), "{rate} a second, {gap} ticks: tick {t}");
            }
        }
        assert!(page.made > 30);
        assert_eq!(room.stats().acts_deferred, 0, "{rate} a second, {gap} ticks: they kept the pace");
    }
}

#[test]
fn a_player_within_the_pace_never_waits() {
    let mut room = Room::<Toy>::new(1, false);
    let seat = room.join().unwrap();
    let mut sent = 0u16;
    // Four at once (a shop's buttons mashed), then ten a second for ten seconds, and four again.
    for t in 1..=400 {
        let n = match t {
            1 | 350 => 4,
            40..=340 if t % 3 == 0 => 1,
            _ => 0,
        };
        send(&mut room, seat, t, sent, n);
        sent += n as u16;
        room.step();
        assert_eq!(room.game().picks, u32::from(sent), "tick {t}: each is done at its own tick");
    }
    assert!(sent > 100);
    assert_eq!(room.stats().acts_deferred, 0);
}

/// The toy, for players who do act faster: a game names its own pace.
struct Eager(Toy);

impl Game for Eager {
    const NAME: &'static str = "eager";
    const SEATS: usize = Toy::SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    const ACTS_A_SECOND: u32 = 60;
    const ACTS_AT_ONCE: u32 = 32;
    type Input = Push;
    type Act = Pick;
    type Me = <Toy as Game>::Me;
    type Entity = <Toy as Game>::Entity;
    type Event = <Toy as Game>::Event;

    fn new(seed: u64) -> Self {
        Eager(Toy::new(seed))
    }
    fn act(&mut self, seat: usize, a: &Pick, events: &mut Events<Self::Event>) {
        self.0.act(seat, a, events);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Self::Event>) {
        self.0.step(inputs, events);
    }
    fn view(&self, seat: usize, see: &mut View<'_, Self::Entity>) {
        self.0.view(seat, see);
    }
    fn me(&self, seat: usize) -> Self::Me {
        self.0.me(seat)
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

#[test]
fn a_game_names_its_own_pace() {
    let mut room = Room::<Eager>::new(1, false);
    let seat = room.join().unwrap();
    let mut sent = 0u16;
    // A window's worth at once, then two a tick: sixty a second.
    for t in 1..=90 {
        let n = if t == 1 { 32 } else { 2 * usize::from(t > 40) };
        send(&mut room, seat, t, sent, n);
        sent += n as u16;
        room.step();
        assert_eq!(room.game().0.picks, u32::from(sent), "tick {t}");
    }
    assert_eq!(room.stats().acts_deferred, 0);
    // And past its own pace it waits like any other.
    send(&mut room, seat, 91, sent, 32);
    room.step();
    send(&mut room, seat, 92, sent + 32, 8);
    (0..2).for_each(|_| room.step());
    assert!(room.game().0.picks < u32::from(sent) + 40 && room.stats().acts_deferred > 0);
    (0..30).for_each(|_| room.step());
    assert_eq!(room.game().0.picks, u32::from(sent) + 40);
}
