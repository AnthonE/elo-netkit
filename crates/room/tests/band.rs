//! A thing at the edge of sight: shown by a plain radius it comes and goes with every step
//! across it, each return a whole record and a thing popping up on the page. A game that asks
//! what it showed the seat last ([`View::was`]) keeps it until it is well past, and it doesn't.
//! That is what a band buys. It saves bytes only of a thing that lies still; one that moves is
//! in view for more ticks, and costs more.

mod rig;

use netkit_room::Room;
use netkit_room::toy::{Me, Pick, Picked, Push, ROCKS, SEATS, SIGHT, Thing, Toy, wander};
use netkit_sim::math::{hypot, sin};
use netkit_sim::{Events, Game, View};
use rig::{Rig, Shape};

/// How much further than [`SIGHT`] a thing once shown is kept.
const BAND: f32 = 2.0;
/// The rock that hovers, as an entity.
const HOVERS: usize = SEATS + ROCKS - 1;

/// The toy, its last rock going a little in and out of seat 0's sight, five times in four
/// seconds: or with `STILL`, lying where seat 0's sight ends as the match begins, for them to
/// walk in and out of. With `KEEPS`, whatever was shown is shown until it is [`BAND`] past sight.
struct Edge<const KEEPS: bool, const STILL: bool = false>(Toy, u32);

impl<const KEEPS: bool, const STILL: bool> Game for Edge<KEEPS, STILL> {
    const NAME: &'static str = "edge";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Edge(Toy::new(seed), 0)
    }
    fn join(&mut self, seat: usize, who: netkit_sim::Who) {
        self.0.join(seat, who);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
        self.1 += 1;
        if STILL && self.1 > 1 {
            return;
        }
        // Towards the middle of the field, so it is never held at the wall.
        // (Lying, a little outside: the first steps towards it are walked before any input lands.)
        let out = if STILL { SIGHT + 0.2 } else { SIGHT + 0.6 * sin(self.1 as f32 * 0.26) };
        let x = self.0.at[0].x;
        self.0.rocks[ROCKS - 1].x = if x > 0.0 { x - out } else { x + out };
        self.0.rocks[ROCKS - 1].y = self.0.at[0].y;
    }
    fn view(&self, seat: usize, see: &mut View<'_, Self::Entity>) {
        let me = self.0.at[seat];
        let walkers = self.0.at.iter().enumerate().filter(|(k, _)| *k != seat && self.0.here[*k]);
        let walkers = walkers.map(|(k, a)| (k, Thing { x: a.x, y: a.y, kind: 0, tag: a.picked }));
        let rocks = self.0.rocks.iter().enumerate().map(|(k, r)| (SEATS + k, *r));
        for (id, e) in walkers.chain(rocks) {
            let far = hypot(me.x - e.x, me.y - e.y);
            if far < SIGHT || KEEPS && see.was(id) && far < SIGHT + BAND {
                see.put(id, &e);
            }
        }
    }
    fn me(&self, seat: usize) -> Me {
        self.0.me(seat)
    }
    fn predict(me: &mut Me, i: &Push) {
        Toy::predict(me, i);
    }
    fn bot(&self, seat: usize) -> Push {
        self.0.bot(seat)
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

/// Thirty seconds of a player on `line` with the rock at the edge of their sight, standing
/// still as it moves or walking 2.4 in and out as it lies: the bytes sent them, the records
/// among them, and the times the rock came into view on their page.
fn hovered<const KEEPS: bool, const STILL: bool>(line: Shape) -> (u64, u64, u32) {
    let mut rig = Rig::new(Room::<Edge<KEEPS, STILL>>::new(7, false), 3);
    let me = rig.join(line);
    if STILL {
        let towards = if rig.room.game().0.at[0].x > 0.0 { -1.0 } else { 1.0 };
        rig.held =
            Box::new(move |_, t| Push { x: if (t / 12) % 2 == 0 { towards } else { -towards }, y: 0.0 });
    }
    rig.ticks(60);
    let (bytes, records) = (rig.pages[me].down.bytes, rig.room.stats().records);
    let (mut there, mut came) = (false, 0);
    for _ in 0..900 {
        rig.tick_with(|rig, k| {
            let now = rig.now;
            let is = rig.pages[k].client.things(now).any(|(id, _)| id == HOVERS);
            came += u32::from(is && !there);
            there = is;
        });
    }
    (rig.pages[me].down.bytes - bytes, rig.room.stats().records - records, came)
}

#[test]
fn a_thing_at_the_edge_of_sight_kept_a_little_past_it_does_not_come_and_go() {
    println!("30 s, one thing in and out of sight 37 times | bytes down, records, times it came into view");
    for (name, line) in
        [("clean 60 ms", Shape::clean(30.0)), ("lossy 100 ms ±20, 5%", Shape::lossy(50.0, 20.0, 0.05))]
    {
        let (plain, kept) = (hovered::<false, false>(line), hovered::<true, false>(line));
        println!("it moves, {name:<21} by the radius {plain:?}, kept a band past it {kept:?}");
        assert!(plain.2 >= 30, "{name}: it came and went {} times", plain.2);
        assert!(kept.2 <= 1, "{name}: kept, it came into view {} times", kept.2);
        let (plain, kept) = (hovered::<false, true>(line), hovered::<true, true>(line));
        println!("it lies, {name:<21} by the radius {plain:?}, kept a band past it {kept:?}");
        assert!(plain.2 >= 30, "{name}: it came and went {} times", plain.2);
        assert!(kept.2 <= 1, "{name}: kept, it came into view {} times", kept.2);
        assert!(kept.1 < plain.1, "{name}: {} records kept, {} by the radius", kept.1, plain.1);
    }
}

/// A minute of six people wandering among the toy's bots and rocks: the bytes and the records
/// sent whole, all told.
fn wandered<const KEEPS: bool>() -> (u64, u64, u64) {
    let mut rig = Rig::new(Room::<Edge<KEEPS>>::new(7, true), 99);
    (0..6).for_each(|_| _ = rig.join(Shape::lossy(50.0, 20.0, 0.05)));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(1_800);
    let s = rig.room.stats();
    (s.bytes, s.records, s.records_whole)
}

#[test]
fn a_band_costs_a_match_of_wanderers_little_either_way() {
    let (plain, kept) = (wandered::<false>(), wandered::<true>());
    println!(
        "60 s, six wanderers: bytes, records, records whole | by the radius {plain:?}, kept a band past it {kept:?}"
    );
    // More is in view with a band (a ring 2 wide round a sight of 20), and less comes back whole.
    assert!(kept.2 <= plain.2, "{} whole with a band, {} without", kept.2, plain.2);
    assert!(kept.0 < plain.0 * 11 / 10, "{} bytes with a band, {} without", kept.0, plain.0);
}

type Kept = Edge<true>;

/// A step, and whether the rock is out of seat 0's sight after it, and on the page all the same.
fn step(room: &mut Room<Kept>, client: &mut netkit_client::Client<Kept>) -> (bool, bool) {
    room.step();
    room.send(0, &mut |_, b| client.receive(b, 0.0).unwrap());
    let (me, rock) = (room.game().0.at[0], room.game().0.rocks[ROCKS - 1]);
    (hypot(me.x - rock.x, me.y - rock.y) >= SIGHT, client.newest_things().any(|(id, ..)| id == HOVERS))
}

/// To the first tick the rock is out of sight after one it was in: whether it is on the page.
fn leaves(room: &mut Room<Kept>, client: &mut netkit_client::Client<Kept>) -> bool {
    while step(room, client).0 {}
    loop {
        let (out, there) = step(room, client);
        if out {
            return there;
        }
        assert!(there, "in sight and not shown");
    }
}

/// Whoever sits down is shown as someone shown nothing before, whoever had the seat: and so is
/// a player back on a new line, whose page knows nothing.
#[test]
fn a_seat_taken_or_taken_back_was_shown_nothing() {
    let mut room = Room::<Kept>::new(7, false);
    assert_eq!(room.join(), Some(0));
    let mut client = netkit_client::Client::new();
    assert!(leaves(&mut room, &mut client), "shown, it is kept a little past sight");
    room.hold(0);
    assert!(room.back(0));
    assert_eq!(step(&mut room, &mut client), (true, false), "back on a new line: as the old one was shown");
    assert!(leaves(&mut room, &mut client));
    room.leave(0);
    assert_eq!(room.join(), Some(0));
    assert_eq!(step(&mut room, &mut client), (true, false), "someone new in the seat: as the last was shown");
}
