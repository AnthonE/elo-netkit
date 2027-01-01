//! Rooms, each a match on a thread of its own, and which one a player is put in.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use netkit_room::{Room, rules};
use netkit_sim::Game;
use tokio::sync::oneshot;
use wtransport::Connection;
use wtransport::datagram::Datagram;
use wtransport::error::SendDatagramError;

/// Datagrams a room may have waiting. Past it one is dropped, as any may be.
const INBOX: usize = 4_096;
/// How long a room with nobody in it is kept.
const EMPTY: Duration = Duration::from_secs(30);

/// A player's line, as a room needs it: somewhere to send. (A test has its own.)
pub trait Line: Send + 'static {
    /// What comes in on it.
    type Datagram: std::ops::Deref<Target = [u8]> + Send + 'static;

    /// Sends one, never waiting. False only when the line has gone for good: one that can't go
    /// now (too big for the path, no room for it) is one lost, and the next covers it.
    fn send(&self, datagram: &[u8]) -> bool;
}

impl Line for Connection {
    type Datagram = Datagram;

    fn send(&self, datagram: &[u8]) -> bool {
        !matches!(self.send_datagram(datagram), Err(SendDatagramError::NotConnected))
    }
}

/// A seat, and which of its sittings: whoever sat there before, or sits there after, is another.
/// A word about one sitting (that it left, a datagram of its) is never taken as about the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seating {
    pub seat: usize,
    sitting: u32,
}

/// Who comes and who goes. These have a lane of their own, which takes every one: a leave lost
/// behind a crowd of datagrams would leave its seat taken by nobody for good. (It holds at most a
/// few a connection, and the server takes only so many of those: `admit`.)
enum Door<L: Line> {
    Join { line: L, answer: oneshot::Sender<Option<Seating>> },
    Leave(Seating),
}

/// A datagram from a player.
struct Heard<L: Line> {
    from: Seating,
    datagram: L::Datagram,
    at: Instant,
}

/// The room's end of both lanes.
struct Mail<L: Line> {
    door: Receiver<Door<L>>,
    inbox: Receiver<Heard<L>>,
}

/// How a room is doing, read from outside its thread.
#[derive(Default)]
pub struct Gauge {
    pub people: AtomicUsize,
    /// Seats promised to someone on their way in.
    coming: AtomicUsize,
    pub ticks: AtomicU64,
    pub bytes_out: AtomicU64,
    /// Ticks that ended past their time, and the longest step (µs).
    pub late: AtomicU64,
    pub longest_us: AtomicU64,
    over: AtomicBool,
}

pub struct Handle<L: Line = Connection> {
    pub code: String,
    /// Asked for by its code: strangers aren't put in it.
    pub private: bool,
    door: Sender<Door<L>>,
    inbox: SyncSender<Heard<L>>,
    pub gauge: Arc<Gauge>,
}

impl<L: Line> Clone for Handle<L> {
    fn clone(&self) -> Self {
        Self {
            code: self.code.clone(),
            private: self.private,
            door: self.door.clone(),
            inbox: self.inbox.clone(),
            gauge: self.gauge.clone(),
        }
    }
}

impl<L: Line> Handle<L> {
    /// A room's two lanes, and the room's end of them.
    fn lanes(code: String, private: bool) -> (Self, Mail<L>) {
        let ((door, at_door), (inbox, in_box)) = (channel(), sync_channel(INBOX));
        let gauge = Arc::new(Gauge::default());
        (Self { code, private, door, inbox, gauge }, Mail { door: at_door, inbox: in_box })
    }

    /// A datagram of `from`'s, for the room. False if the room has gone.
    pub fn hear(&self, from: Seating, datagram: L::Datagram, at: Instant) -> bool {
        !matches!(self.inbox.try_send(Heard { from, datagram, at }), Err(TrySendError::Disconnected(_)))
    }

    /// `who` has gone. However full the room's hands are, it hears this.
    pub fn leave(&self, who: Seating) {
        let _ = self.door.send(Door::Leave(who));
    }

    /// Seats someone, or `None` if it filled up or closed meanwhile.
    pub async fn join(&self, line: L) -> Option<Seating> {
        let (answer, seat) = oneshot::channel();
        let asked = self.door.send(Door::Join { line, answer }).is_ok();
        let seat = if asked { seat.await.ok().flatten() } else { None };
        self.gauge.coming.fetch_sub(1, Ordering::AcqRel);
        seat
    }
}

/// Why nobody could be seated.
#[derive(Debug, PartialEq, Eq)]
pub enum Full {
    Room,
    Server,
}

pub struct Rooms<G: Game> {
    open: Mutex<BTreeMap<String, Handle>>,
    most: usize,
    bots: bool,
    /// Where seeds and names are drawn: the operating system.
    random: Source,
    _of: std::marker::PhantomData<fn() -> G>,
}

/// Fills a buffer with bytes nobody could have guessed, or says it can't.
type Source = fn(&mut [u8]) -> bool;

fn os(buf: &mut [u8]) -> bool {
    getrandom::fill(buf).is_ok()
}

impl<G: Game> Rooms<G> {
    pub fn new(most: usize, bots: bool) -> Self {
        Self::drawing(most, bots, os)
    }

    fn drawing(most: usize, bots: bool, random: Source) -> Self {
        Self { open: Mutex::new(BTreeMap::new()), most, bots, random, _of: std::marker::PhantomData }
    }

    /// A room for a player who asked for `code`, or for anyone's (an empty code): the fullest with
    /// a seat, or a new one. Their seat is kept until [`Handle::join`] is done.
    pub fn find(&self, code: &str) -> Result<Handle, Full> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, r| !r.gauge.over.load(Ordering::Acquire));
        let taken =
            |r: &Handle| r.gauge.people.load(Ordering::Acquire) + r.gauge.coming.load(Ordering::Acquire);
        let room = if code.is_empty() {
            open.values().filter(|r| !r.private && taken(r) < G::SEATS).max_by_key(|r| taken(r))
        } else {
            let r = open.get(code);
            if r.is_some_and(|r| taken(r) >= G::SEATS) {
                return Err(Full::Room);
            }
            r
        };
        let room = match room {
            Some(r) => r.clone(),
            None if open.len() >= self.most => return Err(Full::Server),
            None => {
                // Every die of the match follows from its seed, and its name is told to anyone:
                // so each is drawn from the operating system, and neither from the other. Nothing
                // a player can learn (when the server started, how many rooms it has made, what
                // they are called) says how a match will roll.
                let random = self.random;
                let name = |_| if code.is_empty() { name(random, &open) } else { Some(code.to_string()) };
                let Some((seed, name)) = seed(random).and_then(|s| Some((s, name(s)?))) else {
                    // Never the clock instead: better no room than one whose dice can be worked out.
                    tracing::error!("the operating system gave no randomness: no room was opened");
                    return Err(Full::Server);
                };
                let r = self.start(name, !code.is_empty(), seed);
                open.insert(r.code.clone(), r.clone());
                r
            }
        };
        room.gauge.coming.fetch_add(1, Ordering::AcqRel);
        Ok(room)
    }

    fn start(&self, code: String, private: bool, seed: u64) -> Handle {
        let (handle, mail) = Handle::lanes(code, private);
        let (g, bots) = (handle.gauge.clone(), self.bots);
        let run = move || {
            // Whatever ends it, a room that is over is seen to be: a panic in a game closes that
            // room and no other.
            struct Over(Arc<Gauge>);
            impl Drop for Over {
                fn drop(&mut self) {
                    self.0.over.store(true, Ordering::Release);
                }
            }
            let _over = Over(g.clone());
            run(Table::<G, Connection>::new(Room::new(seed, bots)), &mail, &g);
        };
        if let Err(e) = thread::Builder::new().name(format!("room {}", handle.code)).spawn(run) {
            tracing::error!("no thread for a room: {e}");
            handle.gauge.over.store(true, Ordering::Release);
        }
        handle
    }

    pub fn list(&self) -> Vec<Handle> {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.values().filter(|r| !r.gauge.over.load(Ordering::Acquire)).cloned().collect()
    }

    /// The most people there may be.
    pub fn seats(&self) -> usize {
        self.most * G::SEATS
    }

    /// Which rules a page must play by to be let in.
    pub fn rules(&self) -> String {
        format!("{:016x}", rules::<G>())
    }
}

/// A match's seed: eight bytes of `random`, and nothing else.
fn seed(random: Source) -> Option<u64> {
    let mut b = [0; 8];
    random(&mut b).then(|| u64::from_le_bytes(b))
}

const LETTERS: &[u8; 23] = b"abcdefghjkmnpqrstuvwxyz";

/// Four letters nobody has, easy to read out: drawn on their own, so a room's name says nothing of
/// its seed. `None` if `random` fails.
fn name<T>(random: Source, open: &BTreeMap<String, T>) -> Option<String> {
    // The most a byte may be and still give each letter the same chance.
    const FAIR: u8 = (256 / LETTERS.len() * LETTERS.len()) as u8;
    let mut s = String::with_capacity(4);
    // (A byte is unfair once in 85, and a name taken far less often than that.)
    for _ in 0..10_000 {
        let mut b = [0; 1];
        if !random(&mut b) {
            return None;
        }
        if b[0] < FAIR {
            s.push(LETTERS[usize::from(b[0]) % LETTERS.len()] as char);
        }
        if s.len() == 4 {
            if !open.contains_key(&s) {
                return Some(s);
            }
            s.clear();
        }
    }
    None
}

/// A room and its players' lines: what a room's thread runs, a step at a time.
struct Table<G: Game, L: Line> {
    room: Room<G>,
    lines: Vec<Option<L>>,
    /// How many times each seat has been sat in ([`Seating`]).
    sittings: Vec<u32>,
    /// Seats whose lines were found gone while sending to them.
    gone: Vec<bool>,
    began: Instant,
}

impl<G: Game, L: Line> Table<G, L> {
    fn new(room: Room<G>) -> Self {
        Self {
            room,
            lines: (0..G::SEATS).map(|_| None).collect(),
            sittings: vec![0; G::SEATS],
            gone: vec![false; G::SEATS],
            began: Instant::now(),
        }
    }

    fn us(&self, t: Instant) -> u64 {
        t.saturating_duration_since(self.began).as_micros() as u64
    }

    /// Whether `who` is the one sitting in their seat now.
    fn sits(&self, who: Seating) -> bool {
        self.sittings.get(who.seat) == Some(&who.sitting)
    }

    /// Takes in what is waiting: who came and went first, then what those seated sent. False once
    /// nobody is left who could ever ask to come in.
    fn hear(&mut self, mail: &Mail<L>, gauge: &Gauge) -> bool {
        loop {
            match mail.door.try_recv() {
                Ok(Door::Join { line, answer }) => {
                    let who = self.room.join().map(|seat| {
                        self.sittings[seat] = self.sittings[seat].wrapping_add(1);
                        self.lines[seat] = Some(line);
                        Seating { seat, sitting: self.sittings[seat] }
                    });
                    if answer.send(who).is_err()
                        && let Some(who) = who
                    {
                        self.leave(who); // they left while they waited
                    }
                }
                Ok(Door::Leave(who)) => self.leave(who),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
        while let Ok(Heard { from, datagram, at }) = mail.inbox.try_recv() {
            // (A packet that isn't one is counted by the room, and is nothing worse.)
            if self.sits(from) {
                let _ = self.room.receive(from.seat, &datagram, self.us(at));
            }
        }
        gauge.people.store(self.room.people(), Ordering::Release);
        true
    }

    /// `who` leaves, if they are still the one in their seat: a leave that comes after the seat
    /// was freed and taken again is about someone who has already gone.
    fn leave(&mut self, who: Seating) {
        if self.sits(who) {
            self.room.leave(who.seat);
            self.lines[who.seat] = None;
        }
    }

    /// A step, and what goes out after it.
    fn step(&mut self, gauge: &Gauge) {
        self.room.step();
        let now = self.us(Instant::now());
        let Self { room, lines, gone, .. } = self;
        room.send(now, &mut |seat, b| {
            if let Some(line) = &lines[seat]
                && !line.send(b)
            {
                gone[seat] = true;
            }
        });
        // A line that has gone is a player who has: the seat is free whether or not word of their
        // leaving ever comes. One that is only quiet, or slow, keeps its seat.
        for seat in 0..gone.len() {
            if std::mem::take(&mut gone[seat]) {
                room.leave(seat);
                lines[seat] = None;
            }
        }
        gauge.people.store(room.people(), Ordering::Release);
        gauge.ticks.fetch_add(1, Ordering::Relaxed);
        gauge.bytes_out.store(room.stats().bytes, Ordering::Relaxed);
    }
}

/// A room's thread: what came in, a step, what goes out, and sleep until the next.
fn run<G: Game, L: Line>(mut table: Table<G, L>, mail: &Mail<L>, gauge: &Gauge) {
    let period = Duration::from_secs_f64(1.0 / f64::from(G::TICK_HZ));
    let mut empty_since = Instant::now();
    let mut next = Instant::now() + period;
    loop {
        if !table.hear(mail, gauge) {
            return; // the server that kept it has gone
        }
        if table.room.people() > 0 {
            empty_since = Instant::now();
        } else if empty_since.elapsed() > EMPTY && gauge.coming.load(Ordering::Acquire) == 0 {
            return;
        }

        let start = Instant::now();
        table.step(gauge);
        gauge.longest_us.fetch_max(start.elapsed().as_micros() as u64, Ordering::Relaxed);

        let now = Instant::now();
        if now > next {
            gauge.late.fetch_add(1, Ordering::Relaxed);
            // Badly behind (a sleeping laptop): carry on from now.
            if now > next + period * 5 {
                next = now;
            }
        } else {
            thread::sleep(next - now);
        }
        next += period;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    use netkit_room::toy::Toy;

    use super::*;

    thread_local! {
        /// Bytes for a test's source to hand out, in order, and how many it has.
        static SCRIPT: RefCell<(Vec<u8>, usize)> = const { RefCell::new((Vec::new(), 0)) };
    }

    fn scripted(buf: &mut [u8]) -> bool {
        SCRIPT.with_borrow_mut(|(bytes, at)| {
            let Some(next) = bytes.get(*at..*at + buf.len()) else { return false };
            buf.copy_from_slice(next);
            *at += buf.len();
            true
        })
    }

    /// A seed and then a name, as a new room draws them, from these bytes.
    fn draw(bytes: &[u8]) -> Option<(u64, String)> {
        SCRIPT.set((bytes.to_vec(), 0));
        let s = seed(scripted)?;
        Some((s, name(scripted, &BTreeMap::<String, ()>::new())?))
    }

    /// A line to nowhere: it counts what it is sent, and can be cut, or made to fail and stay.
    #[derive(Clone, Default)]
    struct Wire {
        sent: Arc<AtomicUsize>,
        cut: Arc<AtomicBool>,
    }

    impl Line for Wire {
        type Datagram = Vec<u8>;

        fn send(&self, _: &[u8]) -> bool {
            self.sent.fetch_add(1, Ordering::Relaxed);
            !self.cut.load(Ordering::Relaxed)
        }
    }

    /// A room with no thread: the test is its clock.
    struct Desk {
        room: Handle<Wire>,
        mail: Mail<Wire>,
        table: Table<Toy, Wire>,
    }

    impl Desk {
        fn new() -> Self {
            let (room, mail) = Handle::lanes("desk".into(), true);
            Self { room, mail, table: Table::new(Room::new(7, false)) }
        }

        fn hear(&mut self) {
            assert!(self.table.hear(&self.mail, &self.room.gauge));
        }

        /// Someone comes in on `line`, as [`Handle::join`] asks, and is answered.
        fn sit(&mut self, line: &Wire) -> Option<Seating> {
            let (answer, mut seat) = oneshot::channel();
            self.room.door.send(Door::Join { line: line.clone(), answer }).unwrap();
            self.hear();
            seat.try_recv().unwrap()
        }

        fn people(&self) -> usize {
            self.table.room.people()
        }
    }

    #[test]
    fn a_leave_gets_through_however_many_datagrams_are_waiting() {
        let mut desk = Desk::new();
        let (a, b) = (Wire::default(), Wire::default());
        let (who, other) = (desk.sit(&a).unwrap(), desk.sit(&b).unwrap());
        // More than the room has room for before it next looks: the rest are dropped, as any may be.
        for _ in 0..INBOX + 500 {
            assert!(desk.room.hear(other, vec![0xFF], Instant::now()));
        }
        desk.room.leave(who);
        desk.hear();
        assert_eq!(desk.people(), 1, "the one who left is not in their seat");
        assert!(desk.table.lines[who.seat].is_none());
        // And the seat is there for the next to come.
        assert_eq!(desk.sit(&Wire::default()).map(|s| s.seat), Some(who.seat));
    }

    #[test]
    fn a_late_leave_is_not_taken_for_whoever_sits_there_now() {
        let mut desk = Desk::new();
        let (a, b) = (Wire::default(), Wire::default());
        let first = desk.sit(&a).unwrap();
        // The line goes before any word of leaving: the room finds out as it sends.
        a.cut.store(true, Ordering::Relaxed);
        desk.table.step(&desk.room.gauge);
        assert_eq!(desk.people(), 0);
        let second = desk.sit(&b).unwrap();
        assert_eq!(second.seat, first.seat, "the seat is taken again");
        assert_ne!(second, first, "by another sitting");
        // Now what the first one's connection sent on its way out arrives: nothing of it is the
        // second's. (What a room can't read, it counts.)
        desk.room.hear(first, vec![0xFF; 3], Instant::now());
        desk.room.leave(first);
        desk.hear();
        assert_eq!(desk.people(), 1, "a leave from before unseated who sits there now");
        assert!(desk.table.lines[second.seat].is_some());
        assert_eq!(desk.table.room.stats().malformed, 0, "a datagram from before was taken as theirs");
        // Their own words are still theirs.
        desk.room.hear(second, vec![0xFF; 3], Instant::now());
        desk.hear();
        assert_eq!(desk.table.room.stats().malformed, 1);
        desk.room.leave(second);
        desk.hear();
        assert_eq!(desk.people(), 0);
    }

    #[test]
    fn a_seat_whose_line_has_gone_is_freed_and_no_other() {
        let mut desk = Desk::new();
        let (gone, quiet) = (Wire::default(), Wire::default());
        let (a, b) = (desk.sit(&gone).unwrap(), desk.sit(&quiet).unwrap());
        // Neither says a word for ten seconds: being quiet is not being gone.
        for _ in 0..10 * Toy::TICK_HZ {
            desk.table.step(&desk.room.gauge);
        }
        assert_eq!(desk.people(), 2, "a player who sent nothing lost their seat");
        assert!(gone.sent.load(Ordering::Relaxed) > 0 && quiet.sent.load(Ordering::Relaxed) > 0);
        // One line goes, and no leave ever comes for it.
        gone.cut.store(true, Ordering::Relaxed);
        desk.table.step(&desk.room.gauge);
        assert_eq!(desk.people(), 1);
        assert_eq!(desk.room.gauge.people.load(Ordering::Relaxed), 1, "and it is counted so outside");
        assert!(desk.table.lines[a.seat].is_none() && desk.table.lines[b.seat].is_some());
        // Nothing more is sent to it, and the other plays on.
        let sent = gone.sent.load(Ordering::Relaxed);
        desk.table.step(&desk.room.gauge);
        assert_eq!(gone.sent.load(Ordering::Relaxed), sent);
        assert_eq!(desk.people(), 1);
    }

    #[test]
    fn a_room_nobody_can_reach_any_more_stops() {
        let Desk { room, mail, mut table } = Desk::new();
        let gauge = room.gauge.clone();
        assert!(table.hear(&mail, &gauge));
        drop(room);
        assert!(!table.hear(&mail, &gauge));
    }

    #[test]
    fn a_rooms_name_is_drawn_apart_from_its_seed() {
        let bytes: Vec<u8> = (0..40).map(|k| k * 5 + 1).collect();
        let (s, n) = draw(&bytes).unwrap();
        assert_eq!(
            s,
            u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            "the seed is the bytes drawn for it"
        );
        // Another seed under the same name, and another name over the same seed.
        let mut other = bytes.clone();
        other[..8].fill(0xEE);
        assert_eq!(draw(&other).unwrap().1, n);
        other = bytes.clone();
        other[8..].iter_mut().for_each(|b| *b ^= 0x55);
        let (s2, n2) = draw(&other).unwrap();
        assert_eq!(s2, s);
        assert_ne!(n2, n);
        // And the name is not what the seed used to make of itself.
        let mut old = s;
        let was: String = {
            old = netkit_sim::rng::splitmix64(old);
            (0..4).map(|k| LETTERS[(old >> (k * 8)) as usize % 23] as char).collect()
        };
        assert_ne!(n, was);
    }

    #[test]
    fn a_name_is_four_of_the_letters_each_as_likely_and_nobody_elses() {
        // Every byte there is, in turn: the three that would favour a letter are passed over.
        SCRIPT.set(((0..=255).rev().collect(), 0));
        let mut count = [0u32; 23];
        for _ in 0..63 {
            let n = name(scripted, &BTreeMap::<String, ()>::new()).unwrap();
            assert_eq!(n.len(), 4);
            n.bytes().for_each(|b| count[LETTERS.iter().position(|l| *l == b).expect("a letter")] += 1);
        }
        assert!(count.iter().all(|c| c.abs_diff(count[0]) <= 1), "{count:?}");
        // One that is taken is passed over for the next.
        SCRIPT.set((vec![0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 6, 7], 0));
        let taken = BTreeMap::from([("abcd".to_string(), ())]);
        assert_eq!(name(scripted, &taken).unwrap(), "efgh");
    }

    #[test]
    fn with_no_randomness_there_is_no_room_and_never_the_clock_instead() {
        fn none(_: &mut [u8]) -> bool {
            false
        }
        let rooms = Rooms::<Toy>::drawing(4, false, none);
        assert_eq!(rooms.find("").err(), Some(Full::Server));
        assert_eq!(rooms.find("ours").err(), Some(Full::Server));
        assert!(rooms.list().is_empty());
        assert_eq!(draw(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), None, "cut short is none, not a shorter one");
    }

    #[test]
    fn the_operating_system_is_asked_and_no_two_draws_are_alike() {
        let seeds: BTreeSet<u64> = (0..256).map(|_| seed(os).unwrap()).collect();
        assert_eq!(seeds.len(), 256);
        // Not a count, a clock or a hash of one: every bit is set in about half of them.
        for bit in 0..64 {
            let set = seeds.iter().filter(|s| *s >> bit & 1 == 1).count();
            assert!((64..=192).contains(&set), "bit {bit} is set in {set} of 256");
        }
        let names: BTreeSet<String> =
            (0..64).map(|_| name(os, &BTreeMap::<String, ()>::new()).unwrap()).collect();
        assert!(names.len() > 60, "{} of 64 differ", names.len());
    }
}
