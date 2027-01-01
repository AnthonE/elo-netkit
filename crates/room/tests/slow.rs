//! A line that carries less than the room sends it. What is over waits somewhere along the line,
//! and the player sees the match as late as the wait is long: seconds. Printed: how old what the
//! player has is, on lines slower than the room.

mod rig;

use netkit_room::Room;
use netkit_sim::math::{cos, sin};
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
/// ticks the room stood in for.
fn slow<const N: usize>(shape: Shape, rate: f64) -> (Had, f64, u64, usize) {
    let mut rig = Rig::new(Room::<Herd<N>>::new(3, false), 4);
    let p = rig.join(shape);
    rig.pages[p].down.slow(rate * 125.0, BUFFER);
    play(&mut rig, 5.0);
    let had = play(&mut rig, 60.0).remove(p);
    let page = &rig.pages[p];
    (had, kbps(&page.down, rig.now), page.down.full, page.stood_in())
}

/// The room sends every seat every tick, whatever its line carries: what is over fills the line,
/// the player sees the match as late as a full line is long, and most of their ticks are stood in
/// for, the page's aim dragged about by what it reads late.
#[ignore = "a player on a line slower than the room sees the match 2.6 to 24 s late"]
#[test]
fn a_player_on_a_line_slower_than_the_room_sees_the_match_nearly_as_it_is() {
    println!(
        "a minute on a line slower than the room, 64 KB waiting at most: how old what the player has is"
    );
    println!(
        "things  line              kb/s | sent kb/s dropped | stood in | age, ms: half   95%   most | beats: half  most"
    );
    const UNEVEN: Shape = Shape::lossy(60.0, 25.0, 0.03);
    type Play = fn(Shape, f64) -> (Had, f64, u64, usize);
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
        let (had, sent, dropped, stood) = play(shape, rate);
        println!(
            "{n:6}  {line:<18}{rate:4.0} | {sent:9.0} {dropped:7} | {stood:8} | {:13.0} {:5.0} {:6.0} | {:11.0} {:5.0}",
            had.age(0.5),
            had.age(0.95),
            had.age(1.0),
            at(had.beats.clone(), 0.5),
            at(had.beats.clone(), 1.0),
        );
        let row = format!("{n} things at {rate} kb/s");
        assert!(had.age(0.5) <= half, "{row}: {} ms old half the time", had.age(0.5));
        assert!(dropped <= drops, "{row}: {dropped} dropped");
        // Late or not, every beat told was heard, in order (`play`), up to what is on its way.
        let due = ((65.0 - had.age(1.0) / 1000.0 - 0.5) * 30.0) as u32 / BEAT;
        assert!(had.beat >= due, "{row}: {} beats heard of {due}", had.beat);
    }
}
