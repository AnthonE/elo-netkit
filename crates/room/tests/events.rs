//! Events are never lost unseen. Each arrives once and in order, far more of them a second than a
//! round trip used to let through; a player owed more than a room keeps is told how many they
//! missed, in their place, and the game may tell again what still holds; nobody is removed, and
//! nobody else waits. And an event reaches only those the game says may hear it.

use std::collections::VecDeque;

use netkit_client::{Client, Heard};
use netkit_room::{OUTBOX, Room};
use netkit_sim::{Events, Game, Hasher, Pcg32, View, Who, record};

record! { pub struct Nil { x: bits(1) } }
record! { pub struct Said { by: bits(4), n: bits(24) } }

/// Who `retell` says an event is by: it carries how many have been told.
const STATE: u32 = 15;
/// Who a seat is told an event is by when it may hear it and not know whose it was.
const SOMEONE: u32 = 14;

/// A game that only talks: so many events to everyone every tick, for so many ticks, each numbered
/// and by the seats in turn. With `fog`, what an odd seat does is an even seat's to know nothing of
/// (seat 1) or to hear without a name (seat 3).
pub struct Loud {
    each: u32,
    until: u32,
    fog: bool,
    t: u32,
    told: u32,
}

/// The seed of a [`Loud`] that tells `each` a tick for `until` ticks.
fn loud(each: u32, until: u32, fog: bool) -> u64 {
    u64::from(each) | u64::from(until) << 16 | u64::from(fog) << 32
}

impl Game for Loud {
    const NAME: &'static str = "loud";
    const SEATS: usize = 4;
    const MAX_ENTITIES: usize = 4;
    type Input = Nil;
    type Act = ();
    type Me = Nil;
    type Entity = Nil;
    type Event = Said;

    fn new(seed: u64) -> Self {
        Loud {
            each: seed as u32 & 0xffff,
            until: (seed >> 16) as u32 & 0xffff,
            fog: seed >> 32 & 1 == 1,
            t: 0,
            told: 0,
        }
    }

    fn step(&mut self, _: &[Nil], events: &mut Events<Said>) {
        self.t += 1;
        if self.t <= self.until {
            for _ in 0..self.each {
                events.all(Said { by: self.told % 4, n: self.told });
                self.told += 1;
            }
        }
    }

    fn hears(&self, seat: usize, e: &Said) -> Option<Said> {
        match (self.fog && seat.is_multiple_of(2), e.by) {
            (true, 1) => None,
            (true, 3) => Some(Said { by: SOMEONE, ..*e }),
            _ => Some(*e),
        }
    }

    // To everyone, as a careless game might: it must reach the one seat all the same.
    fn retell(&self, _: usize, events: &mut Events<Said>) {
        events.all(Said { by: STATE, n: self.told });
    }

    fn view(&self, _: usize, _: &mut View<'_, Nil>) {}

    fn me(&self, _: usize) -> Nil {
        Nil::default()
    }

    fn hash(&self) -> u64 {
        Hasher::default().u64(self.told.into()).finish()
    }
}

/// One way along a line that delays, shuffles and loses.
struct Line {
    going: VecDeque<(f64, Vec<u8>)>,
    ms: f32,
    jitter: f32,
    loss: f32,
}

impl Line {
    fn send(&mut self, r: &mut Pcg32, now: f64, b: &[u8]) {
        if r.unit() < self.loss {
            return;
        }
        let at = now + f64::from(self.ms + r.between(-self.jitter, self.jitter)) / 1000.0;
        self.going.push_back((at, b.to_vec()));
    }

    fn take(&mut self, now: f64) -> Option<(f64, Vec<u8>)> {
        let (k, _) = self.going.iter().enumerate().min_by(|a, b| a.1.0.total_cmp(&b.1.0))?;
        if self.going[k].0 <= now { self.going.remove(k) } else { None }
    }
}

struct Player {
    seat: usize,
    client: Client<Loud>,
    down: Line,
    up: Line,
    /// A page whose frames have stopped (a hidden tab): datagrams still reach it, and it answers
    /// nothing.
    silent: bool,
    /// All it has heard, in order.
    heard: Vec<Heard<Said>>,
    datagrams: u32,
}

struct World {
    room: Room<Loud>,
    players: Vec<Player>,
    r: Pcg32,
    now: f64,
    /// Every datagram is lost both ways: the line is down.
    cut: bool,
}

impl World {
    /// Two players, each on a line of `rtt` ms there and back.
    fn new(seed: u64, rtt: f32, jitter: f32, loss: f32) -> Self {
        let mut room = Room::<Loud>::new(seed, false);
        let line = || Line { going: VecDeque::new(), ms: rtt / 2.0, jitter, loss };
        let players = (0..2)
            .map(|_| Player {
                seat: room.join().unwrap(),
                client: Client::new(),
                down: line(),
                up: line(),
                silent: false,
                heard: vec![],
                datagrams: 0,
            })
            .collect();
        World { room, players, r: Pcg32::new(99, 3), now: 1.0, cut: false }
    }

    /// One server tick, with two frames on each page in it.
    fn tick(&mut self) {
        self.room.step();
        let us = |now: f64| (now * 1e6) as u64;
        let mut out: Vec<(usize, Vec<u8>)> = vec![];
        self.room.send(us(self.now), &mut |s, b| out.push((s, b.to_vec())));
        for (s, b) in out {
            let p = self.players.iter_mut().find(|p| p.seat == s).unwrap();
            p.datagrams += 1;
            if !self.cut {
                p.down.send(&mut self.r, self.now, &b);
            }
        }
        for _ in 0..2 {
            self.now += 1.0 / 60.0;
            for p in &mut self.players {
                while let Some((at, b)) = p.down.take(self.now) {
                    p.client.receive(&b, at).unwrap();
                }
                if p.silent {
                    continue;
                }
                if p.client.update(self.now, Nil::default()) {
                    let mut buf = [0; 1200];
                    let n = p.client.packet(self.now, &mut buf).unwrap();
                    if !self.cut {
                        p.up.send(&mut self.r, self.now, &buf[..n]);
                    }
                }
                while let Some((at, b)) = p.up.take(self.now) {
                    self.room.receive(p.seat, &b, us(at)).unwrap();
                }
                while let Some(h) = p.client.heard(self.now) {
                    p.heard.push(h);
                }
            }
        }
    }

    fn ticks(&mut self, n: u32) {
        (0..n).for_each(|_| self.tick());
    }
}

/// What a player heard, held to what was told: every event in its turn, a gap standing for exactly
/// as many as it says, and after a gap the game's word of where things stand. Returns the events
/// heard, the events missed, and the gaps.
fn account(heard: &[Heard<Said>]) -> (u32, u32, u32) {
    let (mut next, mut events, mut missed, mut gaps) = (0, 0, 0, 0);
    let mut after_gap = false;
    for h in heard {
        match *h {
            Heard::Event(e) if e.by == STATE => {
                assert!(after_gap, "told again only after a gap");
                assert_eq!(e.n, next, "what is told again is how things stand after the gap");
                after_gap = false;
            }
            Heard::Event(e) => {
                assert!(!after_gap, "the game's word comes right after the gap");
                assert_eq!(e.n, next, "in order, each once");
                (next, events) = (next + 1, events + 1);
            }
            Heard::Missed(n) => {
                assert!(n > 0 && !after_gap, "one word for one gap");
                (next, missed, gaps, after_gap) = (next + n, missed + n, gaps + 1, true);
            }
        }
    }
    assert!(!after_gap, "a gap is followed by the game's word");
    assert_eq!(next, events + missed);
    (events, missed, gaps)
}

/// Events a second one player hears of `each` told a tick for 20 seconds, 2% of datagrams lost; and
/// how many they were told they missed.
fn carried(each: u32, rtt: f32) -> (u32, u32) {
    let mut w = World::new(loud(each, 600, false), rtt, 0.0, 0.02);
    w.ticks(600);
    let (events, _, _) = account(&w.players[0].heard);
    w.ticks(150);
    let (_, missed, _) = account(&w.players[0].heard);
    assert_eq!(account(&w.players[0].heard).0 + missed, each * 600, "all of it is accounted for");
    (events / 20, missed)
}

/// Before events went in a sliding window this printed 390, 252, 137 and 93 events a second at 50,
/// 100, 200 and 300 ms, and past that they were dropped with nothing said.
#[test]
fn the_most_events_a_second_at_four_round_trips() {
    for rtt in [50.0, 100.0, 200.0, 300.0] {
        let mut most = 0;
        for each in [8, 32, 64, 128, 256] {
            let (a_second, missed) = carried(each, rtt);
            println!(
                "{rtt} ms: {each} a tick ({} a second): {a_second} a second heard as they came, {missed} missed",
                each * 30
            );
            most = most.max(a_second);
            if each <= 32 {
                assert_eq!(missed, 0, "{rtt} ms, {each} a tick: well inside what the line carries");
            }
        }
        println!("{rtt} ms there and back: at most {most} events a second");
        assert!(most >= 1_000, "{rtt} ms: {most} a second");
    }
}

#[test]
fn past_what_the_line_carries_events_wait_and_then_a_gap_says_how_many_were_missed() {
    // 7,680 a second for ten seconds, over 300 ms: several times what gets through.
    let mut w = World::new(loud(256, 300, false), 300.0, 20.0, 0.02);
    w.ticks(300);
    for p in &w.players {
        assert_eq!(w.room.who(p.seat), Some(Who::Person));
    }
    w.ticks(300);
    let (mut all_missed, mut all_gaps) = (0, 0);
    for p in &w.players {
        let (events, missed, gaps) = account(&p.heard);
        println!("seat {}: {events} heard, {missed} missed in {gaps} gaps", p.seat);
        assert_eq!(events + missed, 256 * 300, "every event was heard or counted in its place");
        assert!(gaps > 0 && events > OUTBOX as u32);
        let h = p.client.health();
        assert_eq!((h.events_missed, h.event_gaps), (missed, gaps), "and the page can see it");
        (all_missed, all_gaps) = (all_missed + missed, all_gaps + gaps);
        assert_eq!(w.room.who(p.seat), Some(Who::Person), "nobody is removed for it");
    }
    let s = w.room.stats();
    assert_eq!((s.events_dropped, s.event_gaps), (u64::from(all_missed), u64::from(all_gaps)));
}

#[test]
fn a_listener_who_answers_nothing_is_told_once_what_they_missed_and_nobody_waits_on_them() {
    // Two a tick for two minutes: 7,200 events, and one page is hidden for the first minute.
    let mut w = World::new(loud(2, 3_600, false), 100.0, 10.0, 0.02);
    w.ticks(60);
    w.players[0].silent = true;
    let sent_before = w.players[0].datagrams;
    for t in 60..1_860u32 {
        w.tick();
        // The other player hears everything as it happens, all the while.
        let (events, missed, _) = account(&w.players[1].heard);
        assert_eq!(missed, 0);
        assert!(events + 2 * 15 >= 2 * t, "tick {t}: {events} heard by the player who answers");
    }
    let silent = &w.players[0];
    assert_eq!(w.room.who(silent.seat), Some(Who::Person), "a minute of silence and still seated");
    assert!(silent.datagrams - sent_before >= 1_800, "and still sent every tick");
    assert!(w.room.stats().events_dropped > 0 && w.room.stats().event_gaps == 0);

    // They come back.
    w.players[0].silent = false;
    w.ticks(1_740 + 150);
    let (events, missed, gaps) = account(&w.players[0].heard);
    println!("the silent one: {events} heard, {missed} missed in {gaps} gap");
    assert_eq!(gaps, 1, "told once");
    assert_eq!(events + missed, 7_200);
    assert!(missed >= 3_600 - 120 - OUTBOX as u32, "{missed}");
    assert_eq!(u64::from(missed), w.room.stats().events_dropped);
    let h = w.players[0].client.health();
    assert_eq!((h.events_missed, h.event_gaps), (missed, 1));
    assert_eq!(account(&w.players[1].heard), (7_200, 0, 0), "the other never missed one");
}

/// The twin of the two above: nothing in them touches a player who answers, however bad the line.
#[test]
fn a_player_who_answers_on_a_bad_line_hears_everything_and_is_told_of_no_gap() {
    // 300 ms there and back, ±40 ms, one datagram in ten lost each way, and 240 events a second:
    // more than twice what that round trip once carried.
    let mut w = World::new(loud(8, 1_800, false), 300.0, 40.0, 0.1);
    w.ticks(900);
    // And the line goes for two seconds.
    w.cut = true;
    w.ticks(60);
    w.cut = false;
    w.ticks(840 + 300);
    for p in &w.players {
        assert_eq!(account(&p.heard), (8 * 1_800, 0, 0), "seat {}", p.seat);
        assert_eq!(p.client.health().event_gaps, 0);
        assert_eq!(w.room.who(p.seat), Some(Who::Person));
    }
    let s = w.room.stats();
    assert_eq!((s.events_dropped, s.event_gaps, s.malformed), (0, 0, 0));
}

#[test]
fn a_step_that_tells_more_than_a_step_may_is_counted_for_everyone() {
    let mut w = World::new(loud(3_000, 1, false), 100.0, 0.0, 0.0);
    w.ticks(120);
    for p in &w.players {
        let (events, missed, gaps) = account(&p.heard);
        assert_eq!((events, missed, gaps), (1_024, 3_000 - 1_024, 1), "seat {}", p.seat);
    }
}

#[test]
fn an_event_reaches_only_those_the_game_says_may_hear_it() {
    let mut w = World::new(loud(4, 900, true), 100.0, 20.0, 0.05);
    w.ticks(900 + 120);
    let heard = |k: usize| {
        let all = w.players[k].heard.iter().map(|h| match h {
            Heard::Event(e) => *e,
            Heard::Missed(_) => panic!("nothing was missed"),
        });
        all.collect::<Vec<_>>()
    };
    let (even, odd) = (heard(0), heard(1));
    assert_eq!((w.players[0].seat % 2, w.players[1].seat % 2), (0, 1));
    // The odd seat hears all of it, as told.
    assert_eq!(odd.len(), 3_600);
    assert!(odd.iter().enumerate().all(|(k, e)| (e.n, e.by) == (k as u32, k as u32 % 4)));
    // The even seat: nothing of seat 1's, seat 3's with no name on it, the rest whole, in order.
    assert_eq!(even.len(), 2_700);
    assert!(even.iter().all(|e| e.by != 1 && e.by != 3), "a hidden seat's event got out");
    let should = (0..3_600u32).filter(|n| n % 4 != 1).map(|n| (n, if n % 4 == 3 { SOMEONE } else { n % 4 }));
    assert!(even.iter().map(|e| (e.n, e.by)).eq(should));
    assert_eq!(w.room.stats().events_dropped, 0);
}

/// Without a rule of its own a game's events go to whoever they were told to, as they always have.
#[test]
fn a_game_with_no_rule_tells_everyone_as_before() {
    let mut w = World::new(loud(4, 300, false), 100.0, 20.0, 0.05);
    w.ticks(300 + 120);
    for p in &w.players {
        assert_eq!(account(&p.heard), (1_200, 0, 0));
        assert!(p.heard.iter().any(|h| matches!(h, Heard::Event(e) if e.by == 1)));
    }
}

#[test]
fn a_datagram_of_any_bits_is_refused_whole_or_taken_and_never_panics() {
    let mut w = World::new(loud(64, 200, false), 50.0, 0.0, 0.0);
    let mut odd = Client::<Loud>::new();
    let mut dice = Pcg32::new(4, 4);
    for _ in 0..200 {
        w.room.step();
        let mut out = vec![];
        w.room.send(0, &mut |_, b| out.push(b.to_vec()));
        for mut b in out {
            // A few bits turned, or cut short.
            for _ in 0..dice.next_u32() % 4 {
                let at = dice.next_u32() as usize % (b.len() * 8);
                b[at / 8] ^= 1 << (at % 8);
            }
            b.truncate(b.len() - (dice.next_u32() % 3) as usize * (dice.next_u32() as usize % b.len()) / 2);
            let _ = odd.receive(&b, 1.0);
            while odd.heard(1e9).is_some() {}
        }
    }
}
