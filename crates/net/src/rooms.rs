//! Rooms, each a match on a thread of its own, and which one a player is put in.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use netkit_room::{Room, rules};
use netkit_sim::Game;
use netkit_sim::rng::splitmix64;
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
    made: AtomicU64,
    seed: u64,
    _of: std::marker::PhantomData<fn() -> G>,
}

impl<G: Game> Rooms<G> {
    pub fn new(most: usize, bots: bool) -> Self {
        let seed = std::time::UNIX_EPOCH.elapsed().map_or(1, |d| d.as_nanos() as u64);
        let open = Mutex::new(BTreeMap::new());
        Self { open, most, bots, made: AtomicU64::new(0), seed, _of: std::marker::PhantomData }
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
                let seed = splitmix64(self.seed ^ self.made.fetch_add(1, Ordering::Relaxed));
                let name = if code.is_empty() { name(seed, &open) } else { code.to_string() };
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

/// Four letters nobody has, easy to read out.
fn name(mut seed: u64, open: &BTreeMap<String, Handle>) -> String {
    loop {
        seed = splitmix64(seed);
        let s: String =
            (0..4).map(|k| b"abcdefghjkmnpqrstuvwxyz"[(seed >> (k * 8)) as usize % 23] as char).collect();
        if !open.contains_key(&s) {
            return s;
        }
    }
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
