//! What a tick costs a player whose acks come back late: the curve, printed, and held to having
//! no cliff in it. And the lines an honest player may be on, held to going on as changes.

mod rig;

use std::collections::VecDeque;

use netkit_client::Client;
use netkit_room::Room;
use netkit_sim::math::{cos, sin};
use netkit_sim::wire::input::InputPacket;
use netkit_sim::{Events, Game, Record, View, record};
use rig::{Rig, Shape};

record! { struct Mover { x: range(-50.0, 50.0, 14), y: range(-50.0, 50.0, 14), facing: angle(8), hue: bits(5), score: int(12) } }

record! { struct Own { x: float, y: float } }

/// `N` things that all move every tick, in everyone's sight; a score of theirs changes now and
/// then. At `HZ` ticks a second. Forty go in one datagram a tick, three hundred take all three.
struct Herd<const HZ: u32, const N: usize = HERD>(u32);

const HERD: usize = 40;
const CROWD: usize = 300;

impl<const HZ: u32, const N: usize> Herd<HZ, N> {
    fn mover(&self, k: usize) -> Mover {
        let a = self.0 as f32 * 0.9 / HZ as f32 + k as f32;
        Mover {
            x: 40.0 * cos(a),
            y: 40.0 * sin(a * 0.7),
            facing: a,
            hue: k as u32 % 32,
            score: ((self.0 + 7 * k as u32) / (2 * HZ)) as i32 % 2000,
        }
    }
}

impl<const HZ: u32, const N: usize> Game for Herd<HZ, N> {
    const NAME: &'static str = "herd";
    const SEATS: usize = 2;
    const TICK_HZ: u32 = HZ;
    const MAX_ENTITIES: usize = if N <= 64 { 64 } else { 512 };
    type Input = ();
    type Act = ();
    type Me = Own;
    type Entity = Mover;
    type Event = ();

    fn new(_: u64) -> Self {
        Herd(0)
    }
    fn step(&mut self, _: &[()], _: &mut Events<()>) {
        self.0 += 1;
    }
    fn view(&self, _: usize, see: &mut View<'_, Mover>) {
        (0..N).for_each(|k| see.put(k, &self.mover(k)));
    }
    fn me(&self, _: usize) -> Own {
        Own { x: self.0 as f32 * 0.1, y: 1.0 }
    }
    fn hash(&self) -> u64 {
        u64::from(self.0)
    }
}

/// A player watching the herd for `secs`, every ack `lag` ticks older than the packet that
/// carries it (their input is on time: only what the server knows they have is late). Bytes a
/// tick and bits a record (a datagram's, over the records in it) once the match has settled,
/// and whether the page has every mover as the server had it at the end.
fn cost<const HZ: u32, const N: usize>(lag: usize, secs: u32) -> (f64, f64, f64, u64) {
    let mut room = Room::<Herd<HZ, N>>::new(11, false);
    let seat = room.join().unwrap();
    let mut client = Client::<Herd<HZ, N>>::new();
    let mut acks = VecDeque::new();
    let (mut now, mut mail) = (1.0, Vec::new());
    let settle = 4 * HZ;
    let mut from = *room.stats();
    for n in 0..settle + secs * HZ {
        if n == settle {
            from = *room.stats();
        }
        room.step();
        room.send((now * 1e6) as u64, &mut |_, b| mail.push(b.to_vec()));
        for b in mail.drain(..) {
            client.receive(&b, now).expect("a page reads every datagram the room sent it");
        }
        let mut buf = [0; 1200];
        if client.update(now, ()) {
            let len = client.packet(now, &mut buf).unwrap();
            let mut p = InputPacket::<(), ()>::decode(&buf[..len]).unwrap();
            acks.push_back(p.ack);
            p.ack = if acks.len() > lag { acks[acks.len() - 1 - lag] } else { (0, 0, 0) };
            let len = p.encode(&mut buf).unwrap();
            room.receive(seat, &buf[..len], (now * 1e6) as u64).unwrap();
        }
        now += 1.0 / f64::from(HZ);
    }
    // Whatever the acks did, what the page holds is what was sent: the newest of every mover.
    let held: Vec<_> = client.newest_things().collect();
    assert_eq!(held.len(), N, "lag {lag}");
    for (k, tick, e) in held {
        // (Of a crowd not every one fits in a tick: the newest said of each is what is held.)
        assert!(N > HERD || tick == room.tick(), "lag {lag}, mover {k}");
        assert_eq!(e, Herd::<HZ, N>(tick).mover(k).crossed(), "lag {lag}, mover {k}");
    }
    let s = room.stats();
    let bytes = (s.bytes - from.bytes) as f64;
    let records = (s.records - from.records) as f64;
    (
        bytes / f64::from(secs * HZ),
        bytes * 8.0 / records,
        (s.records_whole - from.records_whole) as f64 / records,
        s.own_whole - from.own_whole,
    )
}

#[test]
fn bytes_a_tick_against_ack_lag() {
    println!(
        "ack lag in ticks (ms at 30 Hz, at 60): bytes a tick, bits a record, share whole at 30 Hz; at 60 Hz"
    );
    let mut last: Option<[(f64, f64, f64, u64); 2]> = None;
    for lag in [0, 2, 4, 6, 7, 8, 9, 10, 12, 16, 24, 32, 48, 64, 72, 80, 96, 112, 128, 160] {
        let at = [cost::<30, HERD>(lag, 30), cost::<60, HERD>(lag, 30)];
        let ms = |hz: f64| lag as f64 * 1000.0 / hz;
        println!(
            "{lag:4} ({:5.0} {:5.0}): {:7.1} {:6.1} {:5.2}  {:7.1} {:6.1} {:5.2}",
            ms(30.0),
            ms(60.0),
            at[0].0,
            at[0].1,
            at[0].2,
            at[1].0,
            at[1].1,
            at[1].2
        );
        for (k, now) in at.iter().enumerate() {
            // While the ack is back within 64 records nothing goes whole: two seconds at 30 Hz.
            assert!(lag > 64 || now.2 == 0.0, "lag {lag}: {:.2} of the records went whole", now.2);
            // Nor the player's own state, while it is back within the 64 ticks kept of that.
            assert!(lag > 48 || now.3 == 0, "lag {lag}: their own state went whole {} times", now.3);
            // And no step along the curve is a cliff: the next lag costs a few bytes more.
            if let Some(last) = last {
                assert!(
                    now.0 < last[k].0 * 1.07,
                    "lag {lag}: {:.1} bytes a tick after {:.1}",
                    now.0,
                    last[k].0
                );
            }
        }
        last = Some(at);
    }
}

/// The same for a player sent three datagrams a tick: an ack finds its datagram remembered as
/// many ticks back as one's would be, so the curve has no cliff there either. (It had: 128
/// datagrams were remembered, 42 ticks of three, and past that everything went whole at once,
/// the player's own state too.)
#[test]
fn bytes_a_tick_against_ack_lag_at_three_datagrams_a_tick() {
    println!("ack lag in ticks (ms at 60 Hz): bytes a tick, bits a record, share whole, own state whole");
    let mut last: Option<(f64, f64, f64, u64)> = None;
    for lag in [0, 8, 16, 32, 40, 42, 44, 48, 56, 64, 80, 96, 112, 128, 160] {
        let now = cost::<60, CROWD>(lag, 15);
        println!(
            "{lag:4} ({:5.0}): {:7.1} {:6.1} {:5.2} {:4}",
            lag as f64 * 1000.0 / 60.0,
            now.0,
            now.1,
            now.2,
            now.3
        );
        assert!(lag > 64 || now.2 == 0.0, "lag {lag}: {:.2} of the records went whole", now.2);
        assert!(lag > 48 || now.3 == 0, "lag {lag}: their own state went whole {} times", now.3);
        if let Some(last) = last {
            assert!(now.0 < last.0 * 1.10, "lag {lag}: {:.1} bytes a tick after {:.1}", now.0, last.0);
        }
        last = Some(now);
    }
}

/// 300 ms there and back, uneven, one in a hundred lost, and now and then a fade of 300 ms each
/// way: as far and as bad as a line an honest player is on.
const FAR_FADING: Shape = Shape { fade: 0.003, fade_ms: 300.0, ..Shape::lossy(150.0, 10.0, 0.01) };

/// The share of a player's records that went whole over a minute of watching the herd down a
/// line, and the bytes a tick they were sent.
fn far<const HZ: u32>(shape: Shape) -> (f64, f64) {
    let mut rig = Rig::new(Room::<Herd<HZ>>::new(5, false), 9);
    let p = rig.join(shape);
    rig.ticks(5 * HZ);
    let from = *rig.room.stats();
    rig.ticks(60 * HZ);
    let s = rig.room.stats();
    assert!(rig.pages[p].down.lost > 0 || shape.loss == 0.0);
    (
        (s.records_whole - from.records_whole) as f64 / (s.records - from.records) as f64,
        (s.bytes - from.bytes) as f64 / f64::from(60 * HZ),
    )
}

#[test]
fn a_far_line_that_fades_is_sent_changes_not_whole_records() {
    println!("a line of 300 ms that fades: share of records whole, bytes a tick");
    let (whole, bytes) = far::<30>(FAR_FADING);
    println!("30 Hz: {whole:.3} {bytes:.1}");
    assert!(whole < 0.01, "{whole}");
    let (whole, bytes) = far::<60>(FAR_FADING);
    println!("60 Hz: {whole:.3} {bytes:.1}");
    assert!(whole < 0.01, "{whole}");
    // The twin: the same player on a good wire is sent no more of them whole than that.
    let (near, bytes) = far::<30>(Shape::lossy(10.0, 1.0, 0.0));
    println!("30 Hz, a good wire: {near:.3} {bytes:.1}");
    assert!(near < 0.01, "{near}");
}

#[test]
fn what_a_page_passes_over_it_counts_by_why() {
    let mut room = Room::<Herd<30>>::new(1, false);
    let seat = room.join().unwrap();
    let (mut page, mut other) = (Client::<Herd<30>>::new(), Client::<Herd<30>>::new());
    let mut mail: Vec<Vec<u8>> = Vec::new();
    let mut now = 1.0;
    for _ in 0..20 {
        room.step();
        mail.clear();
        room.send((now * 1e6) as u64, &mut |_, b| mail.push(b.to_vec()));
        for b in &mail {
            page.receive(b, now).unwrap();
        }
        let mut buf = [0; 1200];
        if page.update(now, ()) {
            let len = page.packet(now, &mut buf).unwrap();
            room.receive(seat, &buf[..len], (now * 1e6) as u64).unwrap();
        }
        now += 1.0 / 30.0;
    }
    assert_eq!((page.health().late, page.health().no_baseline, page.health().refused), (0, 0, 0));
    // The same one again: passed over, and no error.
    page.receive(&mail[0], now).unwrap();
    // Cut short, and not a server's at all.
    assert!(page.receive(&mail[0][..5], now).is_err());
    assert!(page.receive(&[0xff; 40], now).is_err());
    assert_eq!((page.health().late, page.health().no_baseline, page.health().refused), (1, 0, 2));
    // A page that took the stream's first datagram and none since has nothing of what this one
    // is a change against.
    assert!(other.receive(&mail[0], now).is_err());
    assert_eq!((other.health().late, other.health().no_baseline, other.health().refused), (0, 1, 0));
}
