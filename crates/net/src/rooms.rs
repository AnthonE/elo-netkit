//! Rooms, each a match on a thread of its own, and which one a player is put in.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use netkit_room::{Room, rules};
use netkit_sim::Game;
use tokio::sync::oneshot;
use wtransport::Connection;
use wtransport::datagram::Datagram;

/// Datagrams and requests a room may have waiting. Past it a datagram is dropped, as any may be.
const INBOX: usize = 4_096;
/// How long a room with nobody in it is kept.
const EMPTY: Duration = Duration::from_secs(30);

pub enum ToRoom {
    Join { line: Connection, answer: oneshot::Sender<Option<usize>> },
    Leave { seat: usize },
    Data { seat: usize, datagram: Datagram, at: Instant },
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

#[derive(Clone)]
pub struct Handle {
    pub code: String,
    /// Asked for by its code: strangers aren't put in it.
    pub private: bool,
    inbox: SyncSender<ToRoom>,
    pub gauge: Arc<Gauge>,
}

impl Handle {
    /// False if the room has gone.
    pub fn send(&self, m: ToRoom) -> bool {
        !matches!(self.inbox.try_send(m), Err(TrySendError::Disconnected(_)))
    }

    /// Seats someone, or `None` if it filled up or closed meanwhile.
    pub async fn join(&self, line: Connection) -> Option<usize> {
        let (answer, seat) = oneshot::channel();
        let asked = self.send(ToRoom::Join { line, answer });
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
        let (inbox, mail) = sync_channel(INBOX);
        let gauge = Arc::new(Gauge::default());
        let (g, bots) = (gauge.clone(), self.bots);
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
            run::<G>(Room::new(seed, bots), &mail, &g);
        };
        if let Err(e) = thread::Builder::new().name(format!("room {code}")).spawn(run) {
            tracing::error!("no thread for a room: {e}");
            gauge.over.store(true, Ordering::Release);
        }
        Handle { code, private, inbox, gauge }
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

/// A room's thread: what came in, a step, what goes out, and sleep until the next.
fn run<G: Game>(mut room: Room<G>, mail: &Receiver<ToRoom>, gauge: &Gauge) {
    let period = Duration::from_secs_f64(1.0 / f64::from(G::TICK_HZ));
    let began = Instant::now();
    let us = |t: Instant| t.saturating_duration_since(began).as_micros() as u64;
    let mut lines: Vec<Option<Connection>> = vec![None; G::SEATS];
    let mut empty_since = Instant::now();
    let mut next = Instant::now() + period;
    loop {
        while let Ok(m) = mail.try_recv() {
            match m {
                ToRoom::Join { line, answer } => {
                    let seat = room.join();
                    if let Some(s) = seat {
                        lines[s] = Some(line);
                    }
                    if answer.send(seat).is_err()
                        && let Some(s) = seat
                    {
                        room.leave(s); // they left while they waited
                        lines[s] = None;
                    }
                }
                ToRoom::Leave { seat } => {
                    room.leave(seat);
                    lines[seat] = None;
                }
                // (A packet that isn't one is counted by the room, and is nothing worse.)
                ToRoom::Data { seat, datagram, at } => {
                    let _ = room.receive(seat, &datagram, us(at));
                }
            }
        }
        gauge.people.store(room.people(), Ordering::Release);
        if room.people() > 0 {
            empty_since = Instant::now();
        } else if empty_since.elapsed() > EMPTY && gauge.coming.load(Ordering::Acquire) == 0 {
            return;
        }

        let start = Instant::now();
        room.step();
        room.send(us(Instant::now()), &mut |seat, b| {
            if let Some(line) = &lines[seat] {
                // One that can't go is one lost: the next covers it.
                let _ = line.send_datagram(b);
            }
        });
        gauge.ticks.fetch_add(1, Ordering::Relaxed);
        gauge.bytes_out.store(room.stats().bytes, Ordering::Relaxed);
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
