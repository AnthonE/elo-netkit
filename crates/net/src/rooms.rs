//! Rooms, each a match on a thread of its own, and which one a player is put in.

use std::collections::BTreeMap;
use std::net::IpAddr;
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

use crate::admit::{Limits, whose};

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
    /// Whose share of the rooms it is one of, until it ends: the address it was opened for by
    /// its code. (Nobody's, if it was opened for whoever comes.)
    by: Option<IpAddr>,
    door: Sender<Door<L>>,
    inbox: SyncSender<Heard<L>>,
    pub gauge: Arc<Gauge>,
}

impl<L: Line> Clone for Handle<L> {
    fn clone(&self) -> Self {
        Self {
            code: self.code.clone(),
            private: self.private,
            by: self.by,
            door: self.door.clone(),
            inbox: self.inbox.clone(),
            gauge: self.gauge.clone(),
        }
    }
}

impl<L: Line> Handle<L> {
    /// A room's two lanes, and the room's end of them.
    fn lanes(code: String, private: bool, by: Option<IpAddr>) -> (Self, Mail<L>) {
        let ((door, at_door), (inbox, in_box)) = (channel(), sync_channel(INBOX));
        let gauge = Arc::new(Gauge::default());
        (Self { code, private, by, door, inbox, gauge }, Mail { door: at_door, inbox: in_box })
    }

    /// A datagram of `from`'s, for the room. False if the room has gone.
    pub fn hear(&self, from: Seating, datagram: L::Datagram, at: Instant) -> bool {
        !matches!(self.inbox.try_send(Heard { from, datagram, at }), Err(TrySendError::Disconnected(_)))
    }

    /// `who` has gone. However full the room's hands are, it hears this.
    pub fn leave(&self, who: Seating) {
        let _ = self.door.send(Door::Leave(who));
    }
}

/// A seat kept for someone on their way in ([`Rooms::find`]). However their coming in ends
/// (seated, refused, or given up on half-way, as a deadline does), it is not kept after: a seat
/// kept for nobody would count as taken for good, and its room would never close.
pub struct Kept<L: Line = Connection> {
    room: Handle<L>,
}

impl<L: Line> Kept<L> {
    fn of(room: Handle<L>) -> Self {
        room.gauge.coming.fetch_add(1, Ordering::AcqRel);
        Self { room }
    }

    /// Seats them, or `None` if the room filled up or closed meanwhile. Given up on before the
    /// room answers, a seat it gives all the same is given back.
    pub async fn join(self, line: L) -> Option<(Handle<L>, Seating)> {
        let (answer, seat) = oneshot::channel();
        if self.room.door.send(Door::Join { line, answer }).is_err() {
            return None;
        }
        let mut asked = Asked { room: &self.room, seat, answered: false };
        let who = (&mut asked.seat).await.ok().flatten();
        asked.answered = true;
        who.map(|who| (self.room.clone(), who))
    }
}

impl<L: Line> Drop for Kept<L> {
    fn drop(&mut self) {
        self.room.gauge.coming.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A seat asked for and not yet answered. Dropped then, whatever the room answers is undone: the
/// answer may already be on its way to nobody.
struct Asked<'a, L: Line> {
    room: &'a Handle<L>,
    seat: oneshot::Receiver<Option<Seating>>,
    answered: bool,
}

impl<L: Line> Drop for Asked<'_, L> {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        // From here the room can't answer (it takes the seat back itself when it tries); an
        // answer it had already given is read here, and the seat given back.
        self.seat.close();
        if let Ok(Some(who)) = self.seat.try_recv() {
            self.room.leave(who);
        }
    }
}

/// Why nobody could be seated.
#[derive(Debug, PartialEq, Eq)]
pub enum Full {
    Room,
    Server,
    /// Their address has opened all the rooms it may, for now.
    Share,
}

/// How many more rooms an address may open now: a bucket of its share, filled again over
/// [`EMPTY`], as of `at`. A room lasts at least that long, so nobody who is let open one notices;
/// it is there so that rooms ending sooner would not let one address open them without end.
struct Opener {
    opens: f64,
    at: Instant,
}

impl Opener {
    fn refill(&mut self, now: Instant, share: usize) {
        let gap = now.saturating_duration_since(self.at).as_secs_f64();
        self.opens = (self.opens + gap * share as f64 / EMPTY.as_secs_f64()).min(share as f64);
        self.at = self.at.max(now);
    }
}

/// The rooms there are, and who has been opening them.
#[derive(Default)]
struct Open {
    rooms: BTreeMap<String, Handle>,
    openers: BTreeMap<IpAddr, Opener>,
}

pub struct Rooms<G: Game> {
    open: Mutex<Open>,
    most: usize,
    /// Rooms one address may have open, and may open each [`EMPTY`].
    share: usize,
    /// Whether this machine's own address is let off that.
    loopback_excepted: bool,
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
    pub fn new(most: usize, bots: bool, limits: Limits) -> Self {
        Self::drawing(most, bots, limits, os)
    }

    fn drawing(most: usize, bots: bool, limits: Limits, random: Source) -> Self {
        Self {
            open: Mutex::new(Open::default()),
            most,
            // Never more than half of them, however few there are: no one address has them all.
            share: (limits.rooms_per_address as usize).min(most.div_ceil(2)).max(1),
            loopback_excepted: limits.loopback_excepted,
            bots,
            random,
            _of: std::marker::PhantomData,
        }
    }

    /// A room for a player at `from` who asked for `code`, or for anyone's (an empty code): the
    /// fullest with a seat, or a new one. Their seat is kept until [`Kept::join`] is done.
    ///
    /// A room that exists is anyone's to join. One opened by its code is charged to the address
    /// it is opened for, until it ends: an address has a share of those
    /// ([`Limits::rooms_per_address`]), or sixteen hellos would take every room there is and
    /// leave none for anyone else.
    ///
    /// A room opened for whoever comes (no code) is charged to nobody. One is opened only when
    /// every such room is full, so what an address can make of them is what its connections can
    /// fill ([`Limits::per_address`], already its share of the seats), and it is anyone's from
    /// the moment a seat in it is free. Charged, it would turn strangers away from a server with
    /// room: the third to press play behind one school's address, where two groups had each
    /// opened a room of their own.
    pub fn find(&self, code: &str, from: IpAddr) -> Result<Kept, Full> {
        self.find_at(code, from, Instant::now())
    }

    fn find_at(&self, code: &str, from: IpAddr, now: Instant) -> Result<Kept, Full> {
        let from = from.to_canonical();
        let by = (!code.is_empty() && !(from.is_loopback() && self.loopback_excepted)).then(|| whose(from));
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let Open { rooms, openers } = &mut *open;
        rooms.retain(|_, r| !r.gauge.over.load(Ordering::Acquire));
        // Whoever could open their whole share again needn't be remembered.
        let share = self.share;
        openers.retain(|_, o| {
            o.refill(now, share);
            o.opens < share as f64
        });
        let taken =
            |r: &Handle| r.gauge.people.load(Ordering::Acquire) + r.gauge.coming.load(Ordering::Acquire);
        let room = if code.is_empty() {
            rooms.values().filter(|r| !r.private && taken(r) < G::SEATS).max_by_key(|r| taken(r))
        } else {
            let r = rooms.get(code);
            if r.is_some_and(|r| taken(r) >= G::SEATS) {
                return Err(Full::Room);
            }
            r
        };
        let room = match room {
            Some(r) => r.clone(),
            None if rooms.len() >= self.most => return Err(Full::Server),
            None => {
                if let Some(by) = by {
                    let held = rooms.values().filter(|r| r.by == Some(by)).count();
                    if held >= share || openers.get(&by).is_some_and(|o| o.opens < 1.0) {
                        return Err(Full::Share);
                    }
                }
                // Every die of the match follows from its seed, and its name is told to anyone:
                // so each is drawn from the operating system, and neither from the other. Nothing
                // a player can learn (when the server started, how many rooms it has made, what
                // they are called) says how a match will roll.
                let random = self.random;
                let name = |_| if code.is_empty() { name(random, rooms) } else { Some(code.to_string()) };
                let Some((seed, name)) = seed(random).and_then(|s| Some((s, name(s)?))) else {
                    // Never the clock instead: better no room than one whose dice can be worked out.
                    tracing::error!("the operating system gave no randomness: no room was opened");
                    return Err(Full::Server);
                };
                let r = self.start(name, !code.is_empty(), by, seed);
                rooms.insert(r.code.clone(), r.clone());
                if let Some(by) = by {
                    openers.entry(by).or_insert(Opener { opens: share as f64, at: now }).opens -= 1.0;
                }
                r
            }
        };
        Ok(Kept::of(room))
    }

    fn start(&self, code: String, private: bool, by: Option<IpAddr>, seed: u64) -> Handle {
        let (handle, mail) = Handle::lanes(code, private, by);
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
        open.rooms.values().filter(|r| !r.gauge.over.load(Ordering::Acquire)).cloned().collect()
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
                    // Counted before they are told, so the seat kept for them is never neither.
                    gauge.people.store(self.room.people(), Ordering::Release);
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
            let (room, mail) = Handle::lanes("desk".into(), true, None);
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

    /// A real line over real sockets: the server's end of it, and the player's.
    async fn real_line() -> (Connection, Connection) {
        crate::install_crypto();
        let (identity, _) = crate::endpoint::self_signed_identity().unwrap();
        let (door, _) = crate::endpoint::make_endpoint(0, identity).unwrap();
        let port = door.local_addr().unwrap().port();
        let config = wtransport::ClientConfig::builder()
            .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
            .with_no_cert_validation()
            .build();
        let player = wtransport::Endpoint::client(config).unwrap();
        let (ours, theirs) =
            tokio::join!(async { door.accept().await.await.unwrap().accept().await.unwrap() }, async {
                player.connect(format!("https://127.0.0.1:{port}/play")).await.unwrap()
            },);
        (ours, theirs)
    }

    /// The sweep of seats whose lines have gone rests on what a real connection says of itself:
    /// the tests above are told by a wire of their own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_real_line_says_it_has_gone_once_it_has_and_never_before() {
        let (ours, theirs) = real_line().await;
        // Up, it takes what it is sent, and the player gets it.
        assert!(Line::send(&ours, b"a snapshot"));
        assert_eq!(&*theirs.receive_datagram().await.unwrap(), b"a snapshot");
        // What can't go is lost, and the line is no less there for it: a datagram too big for
        // the path, and far more of them at once than may wait to go out.
        assert!(Line::send(&ours, &[0; 60_000]), "too big a datagram was taken for a line gone");
        for _ in 0..2_000 {
            assert!(Line::send(&ours, &[0; 1_000]), "a full buffer was taken for a line gone");
        }
        // The player goes, with no word to any room: from then on it says so.
        theirs.close(0u32.into(), b"gone");
        ours.closed().await;
        assert!(!Line::send(&ours, b"a snapshot"), "a line that has gone says it is there");
    }

    /// A room's table with a real player in it: the seat is freed by the step that finds their
    /// line gone, with no leave from anyone, and a quiet player beside them keeps theirs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_seat_on_a_real_line_is_freed_when_the_line_goes() {
        let mut table = Table::<Toy, Connection>::new(Room::new(7, false));
        let gauge = Gauge::default();
        let (gone, their_end) = real_line().await;
        let (quiet, _kept) = real_line().await;
        for line in [gone.clone(), quiet] {
            let seat = table.room.join().unwrap();
            table.lines[seat] = Some(line);
        }
        for _ in 0..30 {
            table.step(&gauge);
        }
        assert_eq!(table.room.people(), 2, "a player on a line that is up lost their seat");
        drop(their_end);
        gone.closed().await;
        table.step(&gauge);
        assert_eq!(table.room.people(), 1);
        assert!(table.lines[0].is_none() && table.lines[1].is_some());
    }

    /// Asks for a seat as far as a task gets before it must wait for the room.
    type Asking = std::pin::Pin<Box<dyn Future<Output = Option<(Handle<Wire>, Seating)>>>>;

    fn ask(desk: &Desk) -> Asking {
        let mut asking: Asking = Box::pin(Kept::of(desk.room.clone()).join(Wire::default()));
        let waker = std::task::Waker::noop();
        assert!(asking.as_mut().poll(&mut std::task::Context::from_waker(waker)).is_pending());
        asking
    }

    #[test]
    fn a_seat_kept_for_someone_who_gives_up_is_not_kept_after() {
        let mut desk = Desk::new();
        let coming = |desk: &Desk| desk.room.gauge.coming.load(Ordering::Acquire);
        // Given up on before the room has looked (a deadline passed: the room was slow).
        let asking = ask(&desk);
        assert_eq!(coming(&desk), 1);
        drop(asking);
        assert_eq!(coming(&desk), 0, "a seat is kept for someone who has gone");
        desk.hear();
        assert_eq!(desk.people(), 0, "and the room seated them");
        // Given up on between the room's answer and its being read.
        let asking = ask(&desk);
        desk.hear();
        assert_eq!(desk.people(), 1);
        drop(asking);
        desk.hear();
        assert_eq!((desk.people(), coming(&desk)), (0, 0), "the seat the room gave was kept by nobody");
        assert!(desk.table.lines.iter().all(Option::is_none));
    }

    #[test]
    fn whoever_waits_for_their_seat_gets_it() {
        let mut desk = Desk::new();
        let mut asking = ask(&desk);
        desk.hear();
        let waker = std::task::Waker::noop();
        let std::task::Poll::Ready(Some((room, who))) =
            asking.as_mut().poll(&mut std::task::Context::from_waker(waker))
        else {
            panic!("no seat");
        };
        drop(asking);
        desk.hear();
        assert_eq!((desk.people(), room.gauge.coming.load(Ordering::Acquire)), (1, 0));
        assert!(desk.table.sits(who) && desk.table.lines[who.seat].is_some());
    }

    #[test]
    fn a_room_nobody_can_reach_any_more_stops() {
        let Desk { room, mail, mut table } = Desk::new();
        let gauge = room.gauge.clone();
        assert!(table.hear(&mail, &gauge));
        drop(room);
        assert!(!table.hear(&mail, &gauge));
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([203, 0, 113, last])
    }

    #[test]
    fn an_address_opens_its_share_of_the_rooms_and_the_rest_are_for_others() {
        let rooms = Rooms::<Toy>::new(16, false, Limits::default());
        let now = Instant::now();
        let find = |code: &str, from: u8| rooms.find_at(code, ip(from), now).map(|k| k.room.code.clone());
        assert_eq!(find("ours", 1).unwrap(), "ours");
        assert_eq!(find("theirs", 1).unwrap(), "theirs");
        // Its two are open: it is let open no third by a code.
        assert_eq!(find("more", 1).err(), Some(Full::Share));
        assert_eq!(rooms.list().len(), 2, "a room refused was opened");
        // An honest player there is not turned away from what is open: their own rooms, and a
        // friend's by its code.
        assert_eq!(find("ours", 1).unwrap(), "ours");
        assert_eq!(find("friends", 2).unwrap(), "friends");
        assert_eq!(find("friends", 1).unwrap(), "friends");
        // And every other address still has rooms to open, however many the first asks for.
        for k in 0..40 {
            assert_eq!(find(&format!("again-{k}"), 1).err(), Some(Full::Share));
        }
        for from in 3..9 {
            find(&format!("a-{from}"), from).unwrap();
            find(&format!("b-{from}"), from).unwrap();
        }
        find("last", 9).unwrap();
        assert_eq!(rooms.list().len(), 16);
        assert_eq!(find("late", 9).err(), Some(Full::Server), "all sixteen are open");
    }

    #[test]
    fn playing_with_anyone_is_never_charged_to_an_address() {
        let rooms = Rooms::<Toy>::new(16, false, Limits::default());
        let now = Instant::now();
        let find = |code: &str, from: u8| rooms.find_at(code, ip(from), now);
        // Two groups behind one address each open a room of their own: its whole share.
        let _theirs = [find("one", 1).unwrap(), find("two", 1).unwrap()];
        assert_eq!(find("three", 1).err(), Some(Full::Share));
        // A third person there presses play, with no room for anyone open yet: one is opened.
        let mut kept = vec![find("", 1).unwrap()];
        let anyones = kept[0].room.code.clone();
        assert!(!kept[0].room.private && kept[0].room.by.is_none());
        // Everyone after them, there or elsewhere, is put in it while it has a seat...
        for k in 1..Toy::SEATS {
            kept.push(find("", 1 + (k % 2) as u8).unwrap());
            assert_eq!(kept[k].room.code, anyones);
        }
        assert_eq!(rooms.list().len(), 3);
        // ...and the one after it is full is not refused either, with thirteen rooms free: as
        // many behind one address as its connections allow play, whatever it opened by code.
        kept.push(find("", 1).unwrap());
        assert_ne!(kept[Toy::SEATS].room.code, anyones);
        assert_eq!(rooms.list().len(), 4);
        // None of it was taken from the address's own share, or gave it more.
        assert_eq!(find("three", 1).err(), Some(Full::Share));
    }

    #[test]
    fn asking_for_anyones_room_opens_one_only_when_every_seat_in_them_is_taken() {
        let rooms = Rooms::<Toy>::new(16, false, Limits::default());
        // One address asks and asks, and leaves each time: the seat it was kept is free again,
        // so there is one room, however often it asks.
        for _ in 0..200 {
            drop(rooms.find("", ip(1)).unwrap());
        }
        assert_eq!(rooms.list().len(), 1);
        // To have a second it must hold every seat of the first, and a third, of both: rooms for
        // anyone are never more than the seats taken in them (and one), which the share of
        // connections an address has keeps few.
        let mut kept: Vec<_> = (0..Toy::SEATS).map(|_| rooms.find("", ip(1)).unwrap()).collect();
        assert_eq!(rooms.list().len(), 1);
        kept.push(rooms.find("", ip(1)).unwrap());
        assert_eq!(rooms.list().len(), 2);
        // A seat given up in either, and the next to ask gets it: no third.
        kept.swap_remove(0);
        kept.push(rooms.find("", ip(2)).unwrap());
        assert_eq!(rooms.list().len(), 2);
    }

    #[test]
    fn a_room_is_charged_to_its_opener_until_it_ends_and_opening_has_a_pace() {
        let rooms = Rooms::<Toy>::new(16, false, Limits::default());
        let t0 = Instant::now();
        let find =
            |code: &str, at: Duration| rooms.find_at(code, ip(1), t0 + at).map(|k| k.room.code.clone());
        let first = rooms.find_at("one", ip(1), t0).unwrap();
        assert!(find("two", Duration::ZERO).is_ok());
        // One ends (as a room does, half a minute after its last player left). If rooms ever end
        // sooner than that, an address still opens only its share each half minute...
        first.room.gauge.over.store(true, Ordering::Release);
        assert_eq!(find("three", Duration::ZERO).err(), Some(Full::Share));
        assert_eq!(rooms.list().len(), 1);
        // ...and by then it may.
        assert_eq!(find("three", EMPTY / 2 + Duration::from_secs(1)).unwrap(), "three");
        // Two are open again: however long they stay open, they are its two.
        assert_eq!(find("four", EMPTY * 100).err(), Some(Full::Share));
        // Another address waited on none of it.
        assert!(rooms.find_at("theirs", ip(2), t0).is_ok());
    }

    #[test]
    fn no_address_has_every_room_however_few_there_are_and_this_machine_is_let_off() {
        let rooms = Rooms::<Toy>::new(2, false, Limits::default());
        assert!(rooms.find("a", ip(1)).is_ok());
        assert_eq!(rooms.find("b", ip(1)).err(), Some(Full::Share));
        assert!(rooms.find("b", ip(2)).is_ok());
        // The server's own agents and tests come from this machine, as many as they like.
        let rooms = Rooms::<Toy>::new(8, false, Limits::default());
        let here =
            [IpAddr::from([127, 0, 0, 1]), "::1".parse().unwrap(), "::ffff:127.0.0.1".parse().unwrap()];
        for k in 0..8 {
            assert!(rooms.find(&format!("room-{k}"), here[k % 3]).is_ok());
        }
        // Unless it is told they are anyone.
        let rooms = Rooms::<Toy>::new(8, false, Limits { loopback_excepted: false, ..Limits::default() });
        assert!(rooms.find("a", here[0]).is_ok() && rooms.find("b", here[0]).is_ok());
        assert_eq!(rooms.find("c", here[0]).err(), Some(Full::Share));
        // An IPv6 subscriber is its /64: another address in it is the same opener.
        let v6 = |host: u16| IpAddr::from([0x2001, 0xdb8, 1, 2, 0, 0, 0, host]);
        assert!(rooms.find("d", v6(1)).is_ok() && rooms.find("e", v6(2)).is_ok());
        assert_eq!(rooms.find("f", v6(3)).err(), Some(Full::Share));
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
        let rooms = Rooms::<Toy>::drawing(4, false, Limits::default(), none);
        let from = IpAddr::from([203, 0, 113, 1]);
        assert_eq!(rooms.find("", from).err(), Some(Full::Server));
        assert_eq!(rooms.find("ours", from).err(), Some(Full::Server));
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
