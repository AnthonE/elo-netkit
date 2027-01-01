//! What left a player's sight leaves their page, whatever the line lost of the word that it had:
//! a thing gone is asked about until the page is known to know.

mod rig;

use std::collections::VecDeque;

use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{Toy, wander};
use netkit_sim::{Events, Game, View, record};
use rig::{Rig, Shape};

record! { struct Thing { x: range(-50.0, 50.0, 14) } }
record! { struct Own { x: float } }

/// Two things, of which the second is gone after tick 60.
struct Leaves(u32);

impl Game for Leaves {
    const NAME: &'static str = "leaves";
    const SEATS: usize = 2;
    const MAX_ENTITIES: usize = 8;
    type Input = ();
    type Act = ();
    type Me = Own;
    type Entity = Thing;
    type Event = ();

    fn new(_: u64) -> Self {
        Leaves(0)
    }
    fn step(&mut self, _: &[()], _: &mut Events<()>) {
        self.0 += 1;
    }
    fn view(&self, _: usize, see: &mut View<'_, Thing>) {
        see.put(0, &Thing { x: 1.0 });
        if self.0 <= 60 {
            see.put(1, &Thing { x: 5.0 });
        }
    }
    fn me(&self, _: usize) -> Own {
        Own { x: 0.0 }
    }
    fn hash(&self) -> u64 {
        u64::from(self.0)
    }
}

/// The way down loses every datagram of `lost` ticks from the one the second thing goes in, and
/// none after; acks are `lag` ticks late. What the page has twenty seconds on.
fn left(lost: u32, lag: usize) -> Vec<usize> {
    let mut room = Room::<Leaves>::new(1, false);
    let seat = room.join().unwrap();
    let mut page = Client::<Leaves>::new();
    let (mut now, mut up) = (1.0, VecDeque::new());
    for _ in 0..660 {
        room.step();
        let tick = room.tick();
        room.send((now * 1e6) as u64, &mut |_, b| {
            if !(61..61 + lost).contains(&tick) {
                page.receive(b, now).unwrap();
            }
        });
        let mut buf = [0; 1200];
        if page.update(now, ()) {
            let n = page.packet(now, &mut buf).unwrap();
            up.push_back(buf[..n].to_vec());
        }
        while up.len() > lag {
            room.receive(seat, &up.pop_front().unwrap(), (now * 1e6) as u64).unwrap();
        }
        now += 1.0 / 30.0;
    }
    page.newest_things().map(|t| t.0).collect()
}

/// (With two ticks or more lost, both datagrams that said it was gone were: it was then asked
/// about no more, and stayed on the page for good.)
#[test]
fn a_thing_gone_while_the_line_lost_every_word_of_it_is_gone_from_the_page() {
    for lost in [0, 1, 2, 3, 5, 10, 30] {
        for lag in [0, 3, 9] {
            assert_eq!(left(lost, lag), [0], "{lost} ticks lost, acks {lag} ticks late");
        }
    }
}

/// Things a page still has that its player has not seen for two seconds, over eight players'
/// pages after three minutes on `shape` and four seconds of a good line.
fn ghosts(shape: Shape, seed: u64) -> usize {
    let mut rig = Rig::new(Room::<Toy>::new(seed, false), seed + 3);
    (0..8).for_each(|_| _ = rig.join(shape));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(30 * 180);
    rig.pages.iter_mut().for_each(|p| p.line(Shape::clean(20.0)));
    rig.ticks(120);
    let now = rig.room.tick();
    let pages = rig.pages.iter();
    pages
        .map(|p| {
            let see: Vec<usize> = netkit_room::seen(rig.room.game(), p.seat).iter().map(|s| s.0).collect();
            p.client.newest_things().filter(|(k, at, _)| !see.contains(k) && *at + 60 < now).count()
        })
        .sum()
}

/// The twin, on the lines an honest player is on: nothing is left behind on any of them.
#[test]
fn no_line_leaves_a_ghost_on_a_page() {
    let lines = [
        ("a good wire", Shape::lossy(20.0, 2.0, 0.0)),
        ("100 ms, 3 in 100 lost", Shape::lossy(50.0, 10.0, 0.03)),
        ("300 ms, fades of 300 ms", Shape { fade: 0.003, fade_ms: 300.0, ..Shape::lossy(150.0, 10.0, 0.01) }),
    ];
    for (name, shape) in lines {
        let n: usize = (0..3).map(|seed| ghosts(shape, seed)).sum();
        println!("{name}: {n} things left on 24 pages that their players no longer see");
        assert_eq!(n, 0, "{name}");
    }
}
