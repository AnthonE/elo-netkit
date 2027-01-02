//! A line that carries less than the room sends it. What is over waits somewhere along the line,
//! and the player sees the match as late as the wait is long: seconds. The room hears of the wait
//! in its acks and sends that player one tick in four while it lasts, so they see the match a
//! moment ago. Printed: how old what the player has is, on lines slower than the room; and the
//! twins, held to it: a far line, an uneven one and a slow page are sent every tick as ever, a
//! line slow for a while is sent all of it again once it is not, and nobody else in the room is
//! sent a byte less.

mod rig;

use std::time::Instant;

use netkit_room::Room;
use netkit_sim::math::{cos, sin};
use netkit_sim::wire::BitReader;
use netkit_sim::wire::input::InputPacket;
use netkit_sim::wire::snapshot::Header;
use netkit_sim::{Events, Game, View, record};
use rig::{Did, Link, Rig, Shape};

record! { struct Mover { x: range(-50.0, 50.0, 14), y: range(-50.0, 50.0, 14), facing: angle(8), hue: bits(5), score: int(12) } }
record! { struct Own { x: float, y: float } }
record! { struct Beat { n: bits(20) } }

/// `N` things that all move every tick, in everyone's sight, and a beat told to all three times
/// a second, numbered.
struct Herd<const N: usize>(u32);

/// Ticks between beats.
const BEAT: u32 = 10;

impl<const N: usize> Game for Herd<N> {
    const NAME: &'static str = "herd";
    const SEATS: usize = 2;
    const MAX_ENTITIES: usize = 256;
    type Input = ();
    type Act = ();
    type Me = Own;
    type Entity = Mover;
    type Event = Beat;

    fn new(_: u64) -> Self {
        Herd(0)
    }
    fn step(&mut self, _: &[()], events: &mut Events<Beat>) {
        self.0 += 1;
        if self.0.is_multiple_of(BEAT) {
            events.all(Beat { n: self.0 / BEAT });
        }
    }
    fn view(&self, _: usize, see: &mut View<'_, Mover>) {
        for k in 0..N {
            let a = self.0 as f32 * 0.03 + k as f32;
            let m =
                Mover { x: 40.0 * cos(a), y: 40.0 * sin(a * 0.7), facing: a, hue: k as u32 % 32, score: 0 };
            see.put(k, &m);
        }
    }
    fn me(&self, _: usize) -> Own {
        Own { x: self.0 as f32 * 0.1, y: 1.0 }
    }
    fn hash(&self) -> u64 {
        u64::from(self.0)
    }
}

/// 60 ms there and back.
const NEAR: Shape = Shape::clean(30.0);
/// What waits for a slow line before the rest is dropped (bytes).
const BUFFER: usize = 64_000;

/// What a page had over some seconds.
#[derive(Default)]
struct Had {
    /// How old the newest the page had of the match was at each of its frames (ms), and when.
    age: Vec<(f64, f64)>,
    /// From a beat being told to the frame it was heard at (ms); and the last heard.
    beats: Vec<f64>,
    beat: u32,
}

fn at(mut v: Vec<f64>, q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() { f64::NAN } else { v[((v.len() - 1) as f64 * q).round() as usize] }
}

impl Had {
    /// The age it was no older than for this share of its frames.
    fn age(&self, q: f64) -> f64 {
        at(self.age.iter().map(|a| a.1).collect(), q)
    }
}

/// Plays `secs`, and says what each page had the while. Every beat is heard once and in order
/// with none missed, or this fails: what a player is not sent in a tick waits for the next.
fn play<const N: usize>(rig: &mut Rig<Herd<N>>, secs: f64) -> Vec<Had> {
    let mut had: Vec<Had> = rig.pages.iter().map(|_| Had::default()).collect();
    let (hz, until) = (f64::from(Herd::<N>::TICK_HZ), rig.now + secs);
    while rig.now < until {
        if let Did::Frame(k) = rig.step() {
            let (now, server) = (rig.now, rig.server_now());
            let (c, h) = (&mut rig.pages[k].client, &mut had[k]);
            if c.ticks().0 > 0 {
                h.age.push((now, (server - f64::from(c.ticks().0)) / hz * 1000.0));
            }
            while let Some(e) = c.event(now) {
                assert!(h.beat == 0 || e.n == h.beat + 1, "page {k} heard beat {} after {}", e.n, h.beat);
                h.beat = e.n;
                h.beats.push((server - f64::from(e.n * BEAT)) / hz * 1000.0);
            }
            assert_eq!(c.health().events_missed, 0);
        }
    }
    had
}

/// The bytes a second a link was given, with what the line puts round each datagram, in kb/s.
fn kbps(l: &Link, secs: f64) -> f64 {
    (l.bytes + l.offered * rig::WRAP as u64) as f64 * 8.0 / 1000.0 / secs
}

/// A minute watching `N` things down a line of `shape` whose way down carries `kbps`, after
/// five seconds of it: what the page had, what it was sent (kb/s), what the line dropped, and the
/// ticks the room held back and stood in for.
fn slow<const N: usize>(shape: Shape, rate: f64) -> (Had, f64, u64, u64, usize) {
    let mut rig = Rig::new(Room::<Herd<N>>::new(3, false), 4);
    let p = rig.join(shape);
    rig.pages[p].down.slow(rate * 125.0, BUFFER);
    play(&mut rig, 5.0);
    let had = play(&mut rig, 60.0).remove(p);
    let (page, s) = (&rig.pages[p], rig.room.stats());
    (had, kbps(&page.down, rig.now), page.down.full, s.ticks_held, page.stood_in())
}

/// Sent every tick as every seat was, what the player had was this old half the time (ms), in
/// the rows' order: 12,800, 12,067, 17,083 and 24,067 with 20 things, 2,583 and 5,133 with 160;
/// the line was full and dropped 814, 723, 1,127, 1,355, 1,033 and 1,876 datagrams in the minute;
/// and 1,846 of the 1,950 ticks at 40 kb/s were stood in for, the page's aim dragged about by
/// what it read late. A line that carries a third of what it is sent is helped less than one that
/// carries three quarters: one tick in four is then most of what it carries.
#[test]
fn a_player_on_a_line_slower_than_the_room_sees_the_match_nearly_as_it_is() {
    println!(
        "a minute on a line slower than the room, 64 KB waiting at most: how old what the player has is"
    );
    println!(
        "things  line              kb/s | sent kb/s dropped | ticks held stood in | age, ms: half   95%   most | beats: half  most"
    );
    const UNEVEN: Shape = Shape::lossy(60.0, 25.0, 0.03);
    type Play = fn(Shape, f64) -> (Had, f64, u64, u64, usize);
    // (The last two: how old half the time at most, and how many dropped.)
    for (n, line, shape, rate, play, half, drops) in [
        (20, "60 ms", NEAR, f64::INFINITY, slow::<20> as Play, 50.0, 0),
        (20, "60 ms", NEAR, 40.0, slow::<20>, 600.0, 0),
        (20, "120 ms, uneven, 3%", UNEVEN, 40.0, slow::<20>, 600.0, 0),
        (20, "60 ms", NEAR, 30.0, slow::<20>, 1_200.0, 0),
        (20, "60 ms", NEAR, 20.0, slow::<20>, 4_000.0, 0),
        (160, "60 ms", NEAR, f64::INFINITY, slow::<160> as Play, 50.0, 0),
        (160, "60 ms", NEAR, 200.0, slow::<160>, 700.0, 0),
        (160, "60 ms", NEAR, 100.0, slow::<160>, 3_500.0, 100),
    ] {
        let (had, sent, dropped, held, stood) = play(shape, rate);
        println!(
            "{n:6}  {line:<18}{rate:4.0} | {sent:9.0} {dropped:7} | {held:10} {stood:8} | {:13.0} {:5.0} {:6.0} | {:11.0} {:5.0}",
            had.age(0.5),
            had.age(0.95),
            had.age(1.0),
            at(had.beats.clone(), 0.5),
            at(had.beats.clone(), 1.0),
        );
        let row = format!("{n} things at {rate} kb/s");
        assert!(had.age(0.5) <= half, "{row}: {} ms old half the time", had.age(0.5));
        assert!(dropped <= drops, "{row}: {dropped} dropped");
        // The twin: a line that carries it all is sent every tick.
        assert_eq!(held == 0, rate.is_infinite(), "{row}: {held} ticks held");
        // Late or not, every beat told was heard, in order (`play`), up to what is on its way.
        let due = ((65.0 - had.age(1.0) / 1000.0 - 0.5) * 30.0) as u32 / BEAT;
        assert!(had.beat >= due, "{row}: {} beats heard of {due}", had.beat);
    }
}

/// Far is not slow: a line's own round trip is not a wait, however long it is and however uneven,
/// and neither is a page that reads what it was sent only now and then. (With the half second
/// counted from nothing and not from the line's own quickest, each of the lines past half a second
/// here was sent one tick in four for good: 1,327 of 1,800 ticks held on the first.)
#[test]
fn a_far_line_an_uneven_one_and_a_slow_page_are_sent_every_tick() {
    println!("line, page: ticks held of 1,800, and how old what the player has is (ms) half the time");
    const FADES: Shape = Shape { fade: 0.003, fade_ms: 400.0, ..Shape::lossy(150.0, 10.0, 0.01) };
    const ROUGH: Shape =
        Shape { shuffle: 0.05, shuffle_ms: 200.0, twice: 0.02, ..Shape::lossy(250.0, 100.0, 0.05) };
    for (name, shape, fps) in [
        ("500 ms there and back", Shape::clean(250.0), 60.0),
        ("a second there and back", Shape::clean(500.0), 60.0),
        ("two seconds there and back", Shape::clean(1_000.0), 60.0),
        ("300 ms, fades of 400 ms", FADES, 60.0),
        ("500 ms, ±100, a twentieth 200 ms late", ROUGH, 60.0),
        ("500 ms, a page of 4 frames a second", Shape::clean(250.0), 4.0),
        ("60 ms, a page of 1 frame a second", NEAR, 1.0),
    ] {
        let mut rig = Rig::new(Room::<Herd<20>>::new(3, false), 4);
        let p = rig.join(shape);
        (rig.pages[p].every, rig.pages[p].stamp_read) = (1.0 / fps, fps < 60.0);
        let had = play(&mut rig, 60.0).remove(p);
        let held = rig.room.stats().ticks_held;
        println!("{name:<40} {held:4} {:6.0}", had.age(0.5));
        assert_eq!(held, 0, "{name}");
    }
}

/// The way up is not the way down: what the room sends waits nowhere for a way up that is slow,
/// long or full, and the room has nothing to send less of. Each is a minute after ten seconds on
/// a near line, and held to no tick held. (With the whole of an ack's lateness taken for a wait
/// on the way down, these were sent one tick in four: 1,305 of 1,800 ticks held on the first.)
#[test]
fn a_way_up_that_grew_longer_or_is_full_is_sent_every_tick() {
    println!("way up: ticks held of 1,800, datagrams a second, stood in for, age (ms) half and most");
    type Does = fn(&mut rig::Page<Herd<20>>, f64);
    let rows: [(&str, Does); 5] = [
        ("700 ms longer", |p, _| p.up.shape = Shape::clean(730.0)),
        ("700 ms longer, ±100, 2% lost", |p, _| p.up.shape = Shape::lossy(730.0, 100.0, 0.02)),
        ("a second longer for 5 s of every 20", |p, t| {
            p.up.shape = Shape::clean(if t % 20.0 < 5.0 { 1_030.0 } else { 30.0 });
        }),
        ("carries 8 kb/s, 8 KB waiting", |p, t| {
            if t == 0.0 {
                p.up.slow(1_000.0, 8_000);
            }
        }),
        ("and down, 300 ms longer each", |p, _| {
            (p.up.shape, p.down.shape) = (Shape::clean(330.0), Shape::clean(330.0));
        }),
    ];
    for (name, does) in rows {
        let mut rig = Rig::new(Room::<Herd<20>>::new(3, false), 4);
        let p = rig.join(NEAR);
        play(&mut rig, 10.0);
        let (from, sent, stood) = (rig.now, rig.pages[p].down.offered, rig.pages[p].stood_in());
        let mut had = Had::default();
        while rig.now < from + 60.0 {
            does(&mut rig.pages[p], ((rig.now - from) * 10.0).round() / 10.0);
            had.age.extend(play(&mut rig, 0.1).remove(p).age);
        }
        let (page, held) = (&rig.pages[p], rig.room.stats().ticks_held);
        println!(
            "{name:<36} {held:4} {:5.1} {:4} {:5.0} {:5.0}",
            (page.down.offered - sent) as f64 / 60.0,
            page.stood_in() - stood,
            had.age(0.5),
            had.age(1.0)
        );
        assert_eq!(held, 0, "{name}");
    }
}

/// Not put right: a way down that grew half a second longer at once, and stays so, reads from
/// the acks as a wait does, and is sent one tick in four for as long as it is so, which shortens
/// nothing. What would be right is every tick again within seconds, which this holds the line to.
/// (Taking a wait that sending less has not moved in five seconds for the line's new length does
/// that, and was not kept: a line that carries just what one tick in four is, and one that is
/// full whatever is sent, hold their waits as steady, were sent every tick again, and heard
/// their events far later for it. Nor does the transport's own round trip tell the two apart,
/// which a server could hand the room: over real sockets through a relay, QUIC's read 63 ms
/// and then 663 for a way down 600 ms longer, and 63 and then 450 to 2,446 for one that
/// carries 8 KB a second of the 13 it is sent. What waits, waits on the path, where it is
/// round trip to QUIC as to the acks; what QUIC keeps to send stayed empty throughout.
/// Tried again as one guess a seat, undone if the seat is behind again within ten seconds: a
/// lateness that stayed within 300 ms for three seconds of being sent less is taken for the
/// line's. The three rows here then hold 0 of the last 1,500 ticks and every other row of this
/// file and of the matrix is as it was, though not every test: the seat the cost test below acks
/// a second late for good is taken for a longer line too and sent every tick, so that test
/// fails its own setup. And a line that carries about what one tick in four is
/// holds its wait as even with nothing lost, and the guess is only found wrong through that
/// wait, by when it is several times as long: 20 things at 18 kb/s with 64 KB waiting were
/// 16,433 ms old half the time where 5,250, and 90 datagrams dropped where 0; at 6 kb/s with
/// 8 KB, 1,519 dropped where 398. Made to wait for three seconds with nothing lost besides, the
/// row with 3% lost holds 238 of its last 1,500 and the line at 18 kb/s is as much worse.)
#[test]
#[ignore = "a way down that grew half a second longer for good is sent one tick in four for good"]
fn a_way_down_that_grew_longer_for_good_is_sent_every_tick_again_in_seconds() {
    println!("way down: ticks held of 1,800, of the last 1,500, and age (ms) half and most");
    let mut worst = 0;
    for (name, shape) in [
        ("600 ms longer", Shape::clean(630.0)),
        ("600 ms longer, ±100, 3% lost", Shape::lossy(630.0, 100.0, 0.03)),
        ("2 s longer", Shape::clean(2_030.0)),
    ] {
        let mut rig = Rig::new(Room::<Herd<20>>::new(3, false), 4);
        let p = rig.join(NEAR);
        play(&mut rig, 10.0);
        rig.pages[p].down.shape = shape;
        play(&mut rig, 10.0);
        let soon = rig.room.stats().ticks_held;
        let had = play(&mut rig, 50.0).remove(p);
        let held = rig.room.stats().ticks_held;
        println!("{name:<30} {held:4} {:4} {:5.0} {:5.0}", held - soon, had.age(0.5), had.age(1.0));
        worst = worst.max(held - soon);
    }
    assert_eq!(worst, 0, "ticks held after ten seconds");
}

/// Whoever takes a seat is measured on their own line: after a player 60 ms away, one a second
/// away is sent every tick.
#[test]
fn a_seat_taken_after_a_near_player_by_a_far_one_is_sent_every_tick() {
    let mut rig = Rig::new(Room::<Herd<20>>::new(3, false), 4);
    let near = rig.join(NEAR);
    play(&mut rig, 5.0);
    let seat = rig.pages[near].seat;
    rig.room.leave(seat);
    rig.pages.clear();
    let far = rig.join(Shape::clean(500.0));
    assert_eq!(rig.pages[far].seat, seat);
    play(&mut rig, 20.0);
    assert_eq!(rig.room.stats().ticks_held, 0);
}

/// A line slow for a while is sent less for that while and no longer: once it carries everything
/// again the player has the match as new as before within a second or so, and is sent every tick.
#[test]
fn a_line_slow_for_a_while_is_sent_every_tick_again_soon_after() {
    let mut rig = Rig::new(Room::<Herd<20>>::new(3, false), 4);
    let p = rig.join(NEAR);
    let rest = play(&mut rig, 10.0).remove(p);
    rig.pages[p].down.slow(5_000.0, BUFFER);
    let slow = play(&mut rig, 20.0).remove(p);
    let held = rig.room.stats().ticks_held;
    // (Quick again, and what waited goes first.)
    rig.pages[p].down.slow(1e7, BUFFER);
    let (cleared, sent) = (rig.now, rig.pages[p].down.offered);
    let after = play(&mut rig, 10.0).remove(p);
    let fresh = rest.age(1.0) + 1.0;
    let back = after.age.iter().rev().find(|a| a.1 > fresh).map_or(0.0, |a| a.0 - cleared);
    let (held_after, sent) = (rig.room.stats().ticks_held - held, rig.pages[p].down.offered - sent);
    println!(
        "40 kb/s for 20 s of 40: what the player had was {:.0} ms old at most before, {:.0} half the time \
         while ({held} ticks held), and as new as before {back:.2} s after, {held_after} ticks held on the way; \
         {sent} datagrams in the 10 s after",
        rest.age(1.0),
        slow.age(0.5),
    );
    assert!(held > 100 && slow.age(0.5) < 700.0);
    assert!(back < 1.0, "as new as before only {back} s after the line cleared");
    assert!(held_after <= 30 && sent >= 300 - 30, "{held_after} ticks held after, {sent} datagrams");
}

/// The twin: whoever shares a room with a player on a slow line is sent what they would be sent
/// without them, to the byte, and has it as soon.
#[test]
fn one_slow_line_in_a_room_is_nobody_elses() {
    let with = |rate: f64| {
        let mut rig = Rig::new(Room::<Herd<20>>::new(3, false), 4);
        let (slow, other) = (rig.join(NEAR), rig.join(NEAR));
        rig.pages[slow].down.slow(rate, BUFFER);
        let had = play(&mut rig, 30.0).remove(other);
        let (p, held) = (&rig.pages[other], rig.room.stats().ticks_held);
        (p.down.offered, p.down.bytes, p.stood_in(), had.age(0.5), had.age(1.0), had.beat, held)
    };
    let (beside, alone) = (with(5_000.0), with(0.0));
    println!("beside a player at 40 kb/s: {beside:?}\nbeside one on a good line: {alone:?}");
    assert!(beside.6 > 100 && alone.6 == 0, "the slow one was held, and only they");
    assert!(beside.0 >= 900, "a datagram every tick");
    assert_eq!(
        (beside.0, beside.1, beside.2, beside.3, beside.4, beside.5),
        (alone.0, alone.1, alone.2, alone.3, alone.4, alone.5)
    );
}

/// What the room spends on a seat in a tick it sends and in one it holds back, for a player who
/// sees 20 things and one who sees 160: the least of a few runs of the middle tick of each kind
/// (ns). A tick held back is neither looked at for the player nor written.
#[test]
fn a_tick_held_back_costs_the_room_next_to_nothing() {
    fn cost<const N: usize>() -> (f64, f64) {
        let mut best = (f64::INFINITY, f64::INFINITY);
        for _ in 0..9 {
            let mut room = Room::<Herd<N>>::new(1, false);
            let seat = room.join().unwrap();
            let (mut ack, mut sent, mut held) = ((0u8, 0u16, 0u32), vec![], vec![]);
            for t in 1..=1_200u32 {
                // Every input in time, every datagram confirmed: at once for the first hundred
                // ticks, and from then on a second after it was sent.
                // (The second is the way down's: the page says it at once.)
                let now = u64::from(t) * 33_333;
                let heard = now + if t > 100 { 1_000_000 } else { 0 };
                let time_ms = (heard / 1000) as u16;
                let p = InputPacket::<(), ()> { ack, time_ms, tick: t, n_inputs: 1, ..Default::default() };
                let mut buf = [0; 64];
                let n = p.encode(&mut buf).unwrap();
                room.receive(seat, &buf[..n], heard).unwrap();
                room.step();
                let (from, mut went) = (Instant::now(), false);
                room.send(now, &mut |_, b| {
                    let h = Header::read(&mut BitReader::new(b)).unwrap();
                    (ack, went) = ((h.stream, h.seq, u32::MAX), true);
                });
                let took = from.elapsed().as_secs_f64() * 1e9;
                if t > 200 {
                    if went { &mut sent } else { &mut held }.push(took);
                }
            }
            assert!(sent.len() == 250 && held.len() == 750 && room.stats().ticks_held >= 800);
            best = (best.0.min(at(sent, 0.5)), best.1.min(at(held, 0.5)));
        }
        best
    }
    println!("things: a tick sent, a tick held back (ns a seat)");
    for (n, (sent, held)) in [(20, cost::<20>()), (160, cost::<160>())] {
        println!("{n:6}: {sent:8.0} {held:6.0}");
        assert!(held * 10.0 < sent, "{n} things: {held} ns held, {sent} sent");
    }
}
