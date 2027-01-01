//! The bad-line rig does what it says: a test that plays over it is only as good as its faults.

mod rig;

use netkit_room::Room;
use netkit_room::toy::{Toy, wander};
use netkit_sim::Game;
use rig::{Link, Rig, Shape};

/// A thousand datagrams, one every 10 ms, each with its number: when each landed, in landing order.
fn thousand(shape: Shape, then: impl Fn(&mut Link, f64)) -> (Link, Vec<(u32, f64)>) {
    let mut l = Link::new(shape, 5, 1);
    let mut landed = vec![];
    for k in 0..1_300u32 {
        let now = f64::from(k) / 100.0;
        then(&mut l, now);
        if k < 1_000 {
            l.send(now, &k.to_le_bytes());
        }
        while let Some((at, b)) = l.take(now) {
            landed.push((u32::from_le_bytes(b.try_into().unwrap()), at));
        }
    }
    (l, landed)
}

#[test]
fn a_link_delays_jitters_loses_shuffles_and_doubles_by_its_shape() {
    let (l, got) = thousand(Shape::clean(40.0), |_, _| {});
    assert_eq!((got.len(), l.lost, l.offered, l.bytes, l.biggest), (1_000, 0, 1_000, 4_000, 4));
    assert!(got.iter().all(|(k, at)| (at - f64::from(*k) / 100.0 - 0.04).abs() < 1e-6), "40 ms, each");
    assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "in order");

    let (_, got) = thousand(Shape::lossy(40.0, 15.0, 0.0), |_, _| {});
    let late = |(k, at): &(u32, f64)| (at - f64::from(*k) / 100.0) * 1000.0;
    let (least, most) = got.iter().map(late).fold((f64::MAX, 0.0), |a, d| (a.0.min(d), f64::max(a.1, d)));
    println!("40 ms ±15: {least:.1} to {most:.1} ms");
    assert!((25.0..27.0).contains(&least) && (53.0..55.01).contains(&most), "{least} to {most}");
    assert!(got.windows(2).any(|w| w[0].0 > w[1].0), "more jitter than the gap between two shuffles them");
    assert!(got.windows(2).all(|w| w[0].1 <= w[1].1), "and they land when they land");

    let (l, got) = thousand(Shape::lossy(40.0, 0.0, 0.2), |_, _| {});
    println!("a fifth lost: {} of 1000", l.lost);
    assert!((150..250).contains(&l.lost) && got.len() as u64 == 1_000 - l.lost);

    let (_, got) = thousand(Shape { shuffle: 0.1, shuffle_ms: 35.0, ..Shape::clean(40.0) }, |_, _| {});
    let behind = got.windows(2).filter(|w| w[0].0 > w[1].0).count();
    println!("a tenth held back 35 ms: {behind} landed behind one sent after it");
    assert!(got.len() == 1_000 && (50..150).contains(&behind));

    let (l, got) = thousand(Shape { twice: 0.1, ..Shape::clean(40.0) }, |_, _| {});
    println!("a tenth doubled: {} landed of 1000", got.len());
    assert!((1_050..1_150).contains(&got.len()) && l.lost == 0);
}

#[test]
fn a_link_fades_goes_down_and_stalls() {
    // A fade: loss in runs, and nothing else lost.
    let (l, got) = thousand(Shape { fade: 0.01, fade_ms: 200.0, ..Shape::clean(40.0) }, |_, _| {});
    let gaps: Vec<u32> = got.windows(2).map(|w| w[1].0 - w[0].0 - 1).filter(|g| *g > 0).collect();
    println!("fades of 200 ms: {} lost in {} runs: {gaps:?}", l.lost, gaps.len());
    assert!(
        gaps.len() >= 3 && gaps.iter().all(|g| (20..=21).contains(g)),
        "each fade is its 200 ms: {gaps:?}"
    );

    // Down for two seconds from the third: exactly those are lost.
    let (l, got) = thousand(Shape::clean(40.0), |l, now| {
        if now == 3.0 {
            l.cut(now, 2.0);
        }
    });
    assert_eq!(l.lost, 200);
    assert!(got.iter().all(|(k, _)| !(300..500).contains(k)) && got.len() == 800);

    // Down until mended.
    let (l, _) = thousand(Shape::clean(40.0), |l, now| {
        if now == 3.0 {
            l.cut(now, f64::INFINITY);
        } else if now == 4.0 {
            l.mend();
        }
    });
    assert_eq!(l.lost, 100);

    // Stalled for a second: nothing is lost, nothing lands meanwhile, and then all of it at once
    // and in order.
    let (l, got) = thousand(Shape::clean(40.0), |l, now| {
        if now == 3.0 {
            l.stall(now, 1.0);
        }
    });
    assert_eq!((l.lost, got.len()), (0, 1_000));
    assert!(got.iter().all(|(_, at)| !(3.0..4.0).contains(at)));
    let together = got.iter().filter(|(_, at)| *at == 4.0).count();
    assert!((100..=105).contains(&together), "{together} landed as it ended");
    assert!(got.windows(2).all(|w| w[0].0 < w[1].0));
}

#[test]
fn a_slow_link_makes_what_is_over_its_rate_wait_and_drops_what_has_no_room() {
    // A datagram every 10 ms weighs 52 bytes with what the line puts round it: 5,200 a second.
    assert_eq!(rig::WRAP, 48);
    // A line that carries more than that is no slower for it.
    let (l, got) = thousand(Shape::clean(40.0), |l, now| {
        if now == 0.0 {
            l.slow(10_000.0, 5_200);
        }
    });
    assert_eq!((got.len(), l.full), (1_000, 0));
    assert!(got.iter().all(|(k, at)| at - f64::from(*k) / 100.0 < 0.0453), "its own 5 ms and the 40");

    // One that carries half of it, with a second's worth of room: the wait grows to two seconds,
    // and from then on every other one is dropped at the tail. What lands is in order, 20 ms apart.
    let (l, got) = thousand(Shape::clean(40.0), |l, now| {
        if now == 0.0 {
            l.slow(2_600.0, 5_200);
        }
    });
    let late = |(k, at): &(u32, f64)| at - f64::from(*k) / 100.0;
    let most = got.iter().map(late).fold(0.0, f64::max);
    println!(
        "half the rate, 5,200 bytes of room: {} landed, {} dropped, {most:.2} s at most",
        got.len(),
        l.full
    );
    assert!((590..=610).contains(&got.len()) && l.full == l.lost && l.full == 1_000 - got.len() as u64);
    assert!((2.0..2.05).contains(&most), "{most}");
    assert!(got.windows(2).all(|w| w[0].0 < w[1].0 && (w[1].1 - w[0].1 - 0.02).abs() < 1e-6));
    let dropped: Vec<u32> = got.windows(2).map(|w| w[1].0 - w[0].0 - 1).collect();
    assert!(dropped[..190].iter().all(|d| *d == 0) && dropped[250..].iter().all(|d| *d <= 1), "the tail's");

    // Slow for three seconds and then not: what waited goes at the slow line's pace, what is sent
    // after takes its 40 ms, and nothing more is dropped.
    let (l, got) = thousand(Shape::clean(40.0), |l, now| {
        if now == 0.0 {
            l.slow(2_600.0, 5_200);
        } else if now == 3.0 {
            l.slow(0.0, 0);
        }
    });
    println!("the same for 3 s: {} dropped", l.full);
    assert!((40..=60).contains(&l.full), "{}", l.full);
    assert!(got.iter().filter(|(k, _)| *k >= 300).all(|g| (late(g) - 0.04).abs() < 1e-6));
}

/// A match over lines with a little of everything, and all that came of it.
fn played(seed: u64) -> (u64, Vec<[u64; 5]>) {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), seed);
    let bad = Shape {
        ms: 60.0,
        jitter: 25.0,
        loss: 0.05,
        shuffle: 0.05,
        shuffle_ms: 50.0,
        twice: 0.05,
        fade: 0.002,
        fade_ms: 300.0,
    };
    (0..3).for_each(|_| _ = rig.join(bad));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.pages[1].every = 1.0 / 24.0;
    rig.ticks(300);
    let now = rig.now;
    rig.pages[0].freeze(now, 0.8);
    rig.pages[1].hide(now, 1.5);
    rig.pages[2].up.cut(now, 1.0);
    rig.pages[2].down.stall(now, 0.4);
    rig.ticks(300);
    // Every datagram a page was handed was one it could read, whatever was done to the line: the
    // rig fails on one that was not.
    assert_eq!(rig.room.stats().malformed, 0);
    let pages = rig.pages.iter().map(|p| {
        let (snapshot, input) = p.client.ticks();
        [snapshot.into(), input.into(), p.down.lost, p.up.bytes, p.stood_in() as u64]
    });
    (rig.room.game().hash(), pages.collect())
}

#[test]
fn a_seed_plays_the_same_run_every_time_and_another_seed_another() {
    let (a, b, c) = (played(3), played(3), played(4));
    println!("{a:?}");
    assert_eq!(a, b);
    assert_ne!(a, c, "the dice are the seed's");
}

#[test]
fn a_hidden_page_takes_what_comes_and_acks_it_and_a_frozen_one_does_neither() {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    (0..3).for_each(|_| _ = rig.join(Shape::clean(20.0)));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(90);
    let now = rig.now;
    rig.pages[0].hide(now, 1.0);
    rig.pages[1].freeze(now, 1.0);
    let before: Vec<_> = rig.pages.iter().map(|p| (p.client.ticks(), p.up.offered)).collect();
    rig.ticks(29);
    let after: Vec<_> = rig.pages.iter().map(|p| (p.client.ticks(), p.up.offered)).collect();
    // Hidden: snapshots taken as they came, no input made, and once its frames are known to
    // have stopped an ack for each tick's, no more.
    assert!(after[0].0.0 >= before[0].0.0 + 28);
    assert_eq!(after[0].0.1, before[0].0.1);
    assert!((15..=29).contains(&(after[0].1 - before[0].1)), "{}", after[0].1 - before[0].1);
    assert!(!rig.pages[0].awake());
    // Frozen: nothing at all, and the datagrams wait.
    assert_eq!(after[1], before[1]);
    assert!(rig.pages[1].down.going() >= 28);
    // The third is as ever.
    assert!(after[2].0.0 >= before[2].0.0 + 28 && after[2].1 >= before[2].1 + 28);
    // And both are back when their time is up, with everything that was sent them.
    rig.ticks(5);
    assert!(rig.pages.iter().all(|p| p.awake() && p.client.ticks().0 + 2 >= rig.room.tick()));
    assert!(rig.pages[1].down.going() <= 2);
    // The server stood in for the two that sent nothing, and never for the one that did.
    println!("stood in for: {:?}", rig.pages.iter().map(|p| p.stood_in()).collect::<Vec<_>>());
    assert!(rig.pages[0].stood_in() >= 25 && rig.pages[1].stood_in() >= 25);
    assert_eq!(rig.pages[2].stood_in(), 0);
}

#[test]
fn a_page_frames_at_its_own_rate_and_the_server_keeps_its_time() {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    (0..2).for_each(|_| _ = rig.join(Shape::clean(20.0)));
    rig.pages[1].every = 1.0 / 10.0;
    rig.ticks(300);
    assert!((rig.now - 10.0).abs() < 0.04 && rig.room.tick() == 300, "{} s", rig.now);
    assert!((rig.server_now() - rig.now * f64::from(Toy::TICK_HZ)).abs() < 1.01);
    println!("frames in ten seconds: {} and {}", rig.pages[0].frames, rig.pages[1].frames);
    assert!((598..=602).contains(&rig.pages[0].frames) && (99..=101).contains(&rig.pages[1].frames));
    // Ten frames a second is three ticks a frame: every tick's input is made, and sent in bursts.
    assert!(rig.pages[1].up.offered <= 101 && rig.pages[1].client.ticks().1 > 300);
}

#[test]
fn a_server_tick_that_comes_late_is_not_made_up() {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    rig.join(Shape::clean(20.0));
    rig.ticks(60);
    let then = rig.server_now();
    rig.late(0.5);
    // Half a second of frames and no tick: the server's time stands still.
    while rig.step() != rig::Did::Tick {
        assert!(rig.server_now() <= then + 1.0);
    }
    assert!((rig.now - 2.5).abs() < 0.04 && rig.room.tick() == 61, "{} s, tick {}", rig.now, rig.room.tick());
    rig.ticks(30);
    assert_eq!(rig.room.tick(), 91, "and then a tick a tick");
    assert!((rig.now - 3.5).abs() < 0.04);
}

/// The rig is no place for a page to refuse what it was sent and the test to pass all the same.
#[test]
#[should_panic(expected = "a page reads every datagram the room sent it")]
fn a_datagram_a_page_refuses_fails_the_test() {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    rig.join(Shape::clean(20.0));
    rig.ticks(30);
    let now = rig.now;
    rig.pages[0].down.send(now, &[]);
    rig.ticks(3);
}
