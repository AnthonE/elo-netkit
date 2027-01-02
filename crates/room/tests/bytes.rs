//! Every byte a seeded match puts on its lines, each way, as one number a line: a change meant to
//! leave the wire alone (a quicker loop, a cache) leaves these alone, whatever the lines did.
//! One meant to change what is sent, or when, moves them: run with `--nocapture` and take the
//! numbers it prints.

mod rig;

use netkit_room::Room;
use netkit_room::toy::{Me, Pick, Picked, Push, Toy, wander};
use netkit_sim::math::{cos, sin};
use netkit_sim::{Events, Game, View, record};
use rig::{Rig, Shape};

record! {
    struct Mover { x: range(-50.0, 50.0, 14), y: range(-50.0, 50.0, 14), facing: angle(9), speed: float, score: int(12) }
}

/// The toy's walkers among three hundred things everyone sees, two in three of them moving, and
/// thirty things told a tick: more than a tick's datagrams carry, and more than a player who
/// answers nothing may have waiting.
struct Crowd(Toy, u32);

impl Game for Crowd {
    const NAME: &'static str = "crowd";
    const SEATS: usize = Toy::SEATS;
    const MAX_ENTITIES: usize = 300;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Mover;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Crowd(Toy::new(seed), 0)
    }
    fn act(&mut self, seat: usize, a: &Pick, events: &mut Events<Picked>) {
        self.0.act(seat, a, events);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
        self.1 += 1;
        (0..30).for_each(|k| events.all(Picked { seat: k, what: self.1 }));
    }
    fn retell(&self, seat: usize, events: &mut Events<Picked>) {
        events.to(seat, Picked { seat: 1, what: self.0.picks });
    }
    fn view(&self, seat: usize, see: &mut View<'_, Mover>) {
        for k in 0..Self::MAX_ENTITIES {
            let a = if k % 3 == 0 { 0.0 } else { self.1 as f32 * 0.05 } + k as f32;
            let e = Mover {
                x: 60.0 * cos(a),
                y: 40.0 * sin(a * 0.7),
                facing: a,
                speed: a * 0.1,
                score: k as i32,
            };
            see.put_first(k, &e, 1.0 + ((k + seat) % 5) as f32);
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

/// A match of six on `shape` lines with bots, `during` called before each of 900 ticks: every
/// line's bytes down and up, as one number.
fn said<G: Game<Input = Push, Act = Pick>>(shape: Shape, mut during: impl FnMut(&mut Rig<G>, u32)) -> u64 {
    let mut rig = Rig::new(Room::<G>::new(7, true), 99);
    (0..6).for_each(|_| _ = rig.join(shape));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    for n in 0..900 {
        if n % 20 == 7 {
            rig.pages.iter_mut().for_each(|p| _ = p.client.act(Pick { what: n }));
        }
        during(&mut rig, n);
        rig.tick();
    }
    let all = rig.pages.iter().flat_map(|p| [p.down.said, p.up.said]);
    all.fold(0xcbf2_9ce4_8422_2325, |h, said| (h ^ said).wrapping_mul(0x100_0000_01b3))
}

#[test]
fn a_seeded_match_says_the_same_bytes() {
    let bad = Shape { shuffle: 0.1, shuffle_ms: 80.0, twice: 0.05, ..Shape::lossy(50.0, 20.0, 0.3) };
    let runs = [
        ("clean", said::<Toy>(Shape::clean(30.0), |_, _| {})),
        ("lossy", said::<Toy>(Shape::lossy(50.0, 20.0, 0.05), |_, _| {})),
        ("bad", said::<Toy>(bad, |_, _| {})),
        // One seat's way up holds everything for 100 ticks, and another's page is frozen.
        (
            "stalled",
            said::<Toy>(Shape::lossy(40.0, 10.0, 0.02), |rig, n| {
                if n == 200 || n == 500 {
                    let now = rig.now;
                    rig.pages[1].up.stall(now, 100.0 / 30.0);
                    rig.pages[2].freeze(now, 100.0 / 30.0);
                }
            }),
        ),
        // One page out of view, one way down gone for fourteen seconds, one line too slow for the match.
        (
            "hidden, cut and slow",
            said::<Toy>(Shape::lossy(40.0, 10.0, 0.02), |rig, n| {
                let now = rig.now;
                match n {
                    150 => rig.pages[0].hide(now, 10.0),
                    300 => rig.pages[3].down.cut(now, 14.0),
                    400 => rig.pages[4].down.slow(2_500.0, 64_000),
                    _ => {}
                }
            }),
        ),
        // Three datagrams a tick and not room enough, on lines that lose; one page frozen until
        // more was told than is kept for it.
        (
            "crowded",
            said::<Crowd>(Shape::lossy(50.0, 20.0, 0.1), |rig, n| {
                if n == 300 {
                    let now = rig.now;
                    rig.pages[5].freeze(now, 5.0);
                }
            }),
        ),
    ];
    for (name, said) in runs {
        println!("(\"{name}\", {said:#018x}),");
    }
    let held = [
        0xa01a647a5f4e1dba,
        0xd27ab5c0a416665d,
        0xb5426e1313a72720,
        0x6013a67a43501c31,
        0xad563c354abad820,
        0x6f79e50d1074e2ef,
    ];
    assert_eq!(runs.map(|r| r.1), held);
}

/// One thing, and it is the record's default.
struct Still(Toy);

impl Game for Still {
    const NAME: &'static str = "still";
    const SEATS: usize = Toy::SEATS;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Mover;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Still(Toy::new(seed))
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
    }
    fn view(&self, _: usize, see: &mut View<'_, Mover>) {
        see.put(0, &Mover::default());
    }
    fn me(&self, seat: usize) -> Me {
        self.0.me(seat)
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

/// A thing first shown as its record's default is packed like any other: a default record's
/// words are not all zero (a range's zero is the middle of it), so words never made are not
/// taken for its own.
#[test]
fn a_thing_first_shown_as_the_default_record_is_packed() {
    let seen = netkit_room::seen(&Still::new(1), 0);
    let (id, e) = seen[0];
    assert_eq!((seen.len(), id), (1, 0));
    assert!(e.x.abs() < 0.01 && e.y.abs() < 0.01, "a default record arrived at ({}, {})", e.x, e.y);
}
