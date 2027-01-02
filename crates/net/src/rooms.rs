//! Rooms, each a match on a thread of its own, and which one a player is put in.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bytes::{BufMut, BytesMut};
use netkit_room::{Room, Stats, rules};
use netkit_sim::wire::MAX_DATAGRAM;
use netkit_sim::{Game, Salt};
use tokio::sync::{oneshot, watch};
use wtransport::Connection;
use wtransport::datagram::Datagram;
use wtransport::error::SendDatagramError;
use wtransport::quinn;

use crate::admit::{Limits, whose};
use crate::counts::{Counts, RoomCounts, now_us, up};
use crate::tapes::{Reel, Tapes};

/// Datagrams a room may have waiting. Past it one is dropped, as any may be, and counted
/// (`inbox_full`).
pub const INBOX: usize = 4_096;
/// How long a room's thread may go without finishing a tick before the room is reported stalled
/// (or four of its ticks, if that is longer). A stalled room is counted, named in `/status.json`
/// and offered to nobody who is joining. It is not ended, and nobody in it is touched: if its
/// thread comes back, so does the room.
pub const STALLED: Duration = Duration::from_secs(3);
/// How long a room has to make its game ([`Game::new`]) before it is called stalled for not
/// having: longer than a tick may take, since a world may take a while to make, and whoever asks
/// for a room still being made is better kept waiting for their seat than told it isn't answering.
pub const STARTING: Duration = Duration::from_secs(10);
/// The window a room's worst tick is kept over ([`Gauge::worst_us`]).
pub const WORST_OVER: Duration = Duration::from_secs(10);

/// What became of a datagram given to a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sent {
    /// It is on its way, or waiting to be.
    #[default]
    Went,
    /// It waits to go, and the oldest waiting was dropped to make room for it: the line is
    /// slower than what it is sent.
    Crowded,
    /// Not taken: too large for the line's path.
    TooLarge,
    /// Not taken: the other end takes no datagrams.
    Refused,
    /// The line has gone for good.
    Gone,
}
/// How long a room with nobody in it is kept.
const EMPTY: Duration = Duration::from_secs(30);

/// What each room that has closed said of its salt, and the salt.
type Told = Arc<Mutex<VecDeque<(Arc<str>, String)>>>;

/// How many rooms' salts are kept to tell once they have closed: the last this many
/// ([`Rooms::revealed`]).
pub const REVEALED: usize = 256;

/// Whether the server is taking players, or has been asked to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tide {
    Up,
    /// Nobody new is seated, and whoever is playing has been told: their matches go on for
    /// `secs` more.
    Going {
        secs: u32,
    },
    /// Every line is told why, and closed.
    Gone,
}

/// A player's line, as a room needs it: somewhere to send. (A test has its own.)
pub trait Line: Send + 'static {
    /// What comes in on it.
    type Datagram: std::ops::Deref<Target = [u8]> + Send + 'static;

    /// Sends one, never waiting. [`Sent::Gone`] only when the line has gone for good: one that
    /// can't go now (too big for the path, no room for it) is one lost, which the room counts by
    /// its cause, and the next covers it.
    fn send(&self, datagram: &[u8]) -> Sent;

    /// The largest datagram it carries, in bytes, if that is known: what its other end said it
    /// takes, and the path. Asked once, as a player is seated on it.
    fn limit(&self) -> Option<usize> {
        None
    }

    /// Closes it: the player it was has taken their seat to another.
    fn close(&self) {}

    /// The address at its other end, if it has one: whose share a seat kept for it counts in.
    fn address(&self) -> Option<IpAddr> {
        None
    }
}

/// What a room's thread hands QUIC its datagrams from: blocks of this size, each used again
/// from its start when nothing of it is still waiting to go. (A datagram that waits keeps its
/// whole block, the rest of which is other lines' that went long ago: one line that carries
/// nothing holds a block for each 64 KB the room sent while its datagrams waited, until QUIC
/// drops them for newer ones, where it held [`DATAGRAM_SEND_BUFFER`] of its own at most.)
///
/// [`DATAGRAM_SEND_BUFFER`]: crate::endpoint::DATAGRAM_SEND_BUFFER
const BLOCK: usize = 64 << 10;

/// The most blocks a room's thread keeps. It begins with two and keeps one more each time QUIC
/// still holds some of every one it has: a room that sends more in a tick than its blocks hold
/// comes to as many as its tick takes, and makes no more.
const BLOCKS: usize = 8;

/// An end built on quinn (a bot, an agent) that says it takes datagrams of some size counts
/// each against that with 32 bytes of its own bookkeeping, where the size said allows a frame 9
/// of overhead, and closes the line as a protocol error on one that is over: a datagram within
/// 23 bytes of what such an end said it takes would cost it the match. So a line is taken to
/// carry that much less than QUIC says. (It matters only to a line that takes less than the
/// kit's largest: one that takes more is sent the kit's largest either way. And it is no help
/// to an end that takes a little less than the game can be sent in: the least the game can be
/// is what it is sent, QUIC takes that where the end would not, and the end closes its line
/// on it, out of a match it could not have been sent. Measured in `tests/narrow.rs`: of a
/// game whose least is 39 bytes, an end that says 42 to 70; none such is known. One that says
/// less still is refused here, datagram by datagram, and hears nothing.)
const QUINN_COUNTS: usize = 23;

/// A room's thread's blocks, and which it is writing to.
struct Out {
    blocks: Vec<BytesMut>,
    at: usize,
}

thread_local! {
    static OUT: RefCell<Out> = RefCell::new(Out {
        blocks: {
            let mut blocks = Vec::with_capacity(BLOCKS);
            blocks.extend([block(), block()]);
            blocks
        },
        at: 0,
    });
}

fn block() -> BytesMut {
    let mut block = BytesMut::with_capacity(BLOCK);
    // (Split once now: a block's count of who holds it is made at its first split.)
    drop(block.split());
    block
}

impl Line for Connection {
    type Datagram = Datagram;

    fn send(&self, datagram: &[u8]) -> Sent {
        // QUIC keeps only so much waiting to go out, and drops the oldest for the newest without
        // a word: so it is asked first whether this one fits. (Eight bytes at most are put
        // before it to say whose session it is. The same lock the send itself takes.)
        let crowded = self.quic_connection().datagram_send_buffer_space() < datagram.len() + 8;
        // A connection's first session, which is every page's: its datagrams begin with one
        // byte, 0. Written here into a block this thread keeps and handed to QUIC as a slice of
        // it, where the transport library makes a box for each. (Any other session: its way.)
        let sent = if self.session_id().into_u64() == 0 {
            let whole = OUT.with_borrow_mut(|Out { blocks, at }| {
                // A block at its end is used again from its start if QUIC has let go of all it
                // was handed from it, and if not the next round that QUIC has let go of is.
                // While it holds some of each (a tick's own datagrams not yet gone, in a room
                // that sends more in a tick than its blocks hold; or what waits on a line that
                // carries nothing), one more is kept, and past the most kept one is made in
                // another's place: a block for 64 KB sent.
                if blocks[*at].capacity() <= datagram.len() && !blocks[*at].try_reclaim(BLOCK) {
                    let kept = blocks.len();
                    let free = (1..kept).map(|k| (*at + k) % kept).find(|&k| blocks[k].try_reclaim(BLOCK));
                    match free {
                        Some(k) => *at = k,
                        None if kept < BLOCKS => {
                            blocks.push(block());
                            *at = kept;
                        }
                        None => {
                            *at = (*at + 1) % kept;
                            blocks[*at] = block();
                        }
                    }
                }
                let out = &mut blocks[*at];
                out.put_u8(0);
                out.put_slice(datagram);
                out.split().freeze()
            });
            self.quic_connection().send_datagram(whole).map_err(|e| match e {
                quinn::SendDatagramError::TooLarge => SendDatagramError::TooLarge,
                quinn::SendDatagramError::ConnectionLost(_) => SendDatagramError::NotConnected,
                // (Datagrams are never turned off here: the endpoint is the transport library's.)
                quinn::SendDatagramError::UnsupportedByPeer | quinn::SendDatagramError::Disabled => {
                    SendDatagramError::UnsupportedByPeer
                }
            })
        } else {
            self.send_datagram(datagram)
        };
        match sent {
            Ok(()) if crowded => Sent::Crowded,
            Ok(()) => Sent::Went,
            Err(SendDatagramError::TooLarge) => Sent::TooLarge,
            Err(SendDatagramError::UnsupportedByPeer) => Sent::Refused,
            Err(SendDatagramError::NotConnected) => Sent::Gone,
        }
    }

    fn limit(&self) -> Option<usize> {
        // What QUIC would take now, less what says whose session a datagram is: a byte for a
        // connection's first, which is every page's, eight at most. (One lock, once a seating.
        // What the other end said it takes is said once, at the handshake; the path's share is
        // never under the kit's largest, since QUIC runs on no path that carries under 1,200
        // bytes: so what is read here holds for the line's life.)
        let id = if self.session_id().into_u64() == 0 { 1 } else { 8 };
        self.quic_connection().max_datagram_size().map(|most| most.saturating_sub(id + QUINN_COUNTS))
    }

    fn close(&self) {
        Connection::close(self, 3u32.into(), b"your seat is on another line now");
    }

    fn address(&self) -> Option<IpAddr> {
        Some(self.remote_address().ip())
    }
}

/// The seats kept now for players whose lines have gone, by the address each line was at.
///
/// A seat in use is charged to its connection, and an address has only so many of those
/// ([`Limits::per_address`]). A seat that is kept has no connection: uncharged, one address that
/// joins and cuts its line over and over would leave a kept seat each time and fill the server
/// with nobody. So an address with as many seats kept as it may have connections is seated
/// nowhere new until one is taken back or given up. Nobody seated is touched by this, and nobody
/// taking their own seat back is ever refused by it. (What it bounds: the seats one address has
/// kept, at that share and whatever it had in use the moment it reached it.)
#[derive(Default)]
pub struct KeptFor {
    by: Mutex<BTreeMap<IpAddr, u32>>,
    /// Whether this machine's own address is let off, as it is every other share.
    loopback_excepted: bool,
}

impl KeptFor {
    /// Whose share a seat kept for a line at `from` is charged to: nobody's, for one let off.
    fn whose(&self, from: Option<IpAddr>) -> Option<IpAddr> {
        let from = from?.to_canonical();
        (!(from.is_loopback() && self.loopback_excepted)).then(|| whose(from))
    }

    /// Seats kept now for lines that were at `whose`.
    fn count(&self, whose: IpAddr) -> u32 {
        self.by.lock().unwrap_or_else(|e| e.into_inner()).get(&whose).copied().unwrap_or(0)
    }

    /// One more (`kept`), or one fewer. (Only as a seat is kept and let go: never in a tick
    /// that does neither.)
    fn moved(&self, whose: IpAddr, kept: bool) {
        let mut by = self.by.lock().unwrap_or_else(|e| e.into_inner());
        if kept {
            *by.entry(whose).or_insert(0) += 1;
        } else if let Some(n) = by.get_mut(&whose) {
            *n -= 1;
            if *n == 0 {
                by.remove(&whose);
            }
        }
    }
}

/// A seat, and which of its sittings: whoever sat there before, or sits there after, is another.
/// A word about one sitting (that it left, a datagram of its) is never taken as about the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seating {
    pub seat: usize,
    sitting: u32,
}

/// What proves a seat is theirs to whoever was given it: sixteen bytes from the operating
/// system, told to the player alone when they sit down, and shown again to take the seat back on
/// a new line while it is kept ([`Game::HOLD_SECS`]). It is the whole of the proof, so it is
/// never logged (it does not print), never served, and gone with the sitting it was for. Kept
/// as it is and only in memory: nothing outlives the process that a copy could be taken from.
#[derive(Clone, Copy)]
pub struct Token([u8; 16]);

impl Token {
    fn draw(random: Source) -> Option<Self> {
        let mut b = [0; 16];
        random(&mut b).then_some(Self(b))
    }

    /// As it is told to a player.
    pub fn hex(&self) -> String {
        crate::hex(&self.0)
    }

    /// One a player showed, if it is the shape of one.
    pub fn parse(hex: &str) -> Option<Self> {
        let mut b = [0; 16];
        if hex.len() != 32 || !hex.is_ascii() {
            return None;
        }
        for (k, b) in b.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).ok()?;
        }
        Some(Self(b))
    }

    /// Whether they are the same, in the same time whichever byte differs.
    fn same(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).fold(0, |d, (a, b)| d | (a ^ b)) == 0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

/// A seat given: which, and the token to take it back with, if seats are kept here.
pub type Sat = (Seating, Option<Token>);

/// Who comes and who goes. These have a lane of their own, which takes every one: a leave lost
/// behind a crowd of datagrams would leave its seat taken by nobody for good. (It holds at most a
/// few a connection, and the server takes only so many of those: `admit`.)
enum Door<L: Line> {
    Join {
        line: L,
        answer: oneshot::Sender<Option<Sat>>,
    },
    /// Someone on a new line, for the seat they say is theirs.
    Back {
        line: L,
        seat: usize,
        token: Token,
        answer: oneshot::Sender<Option<Sat>>,
    },
    /// Their line ended. `for_good`: they said they were leaving, or never knew they had sat
    /// down, so the seat is not kept for them.
    Leave {
        who: Seating,
        for_good: bool,
    },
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
    /// What the room has counted, by cause.
    pub counts: RoomCounts,
    /// The server's counts, where each of the room's is counted too.
    all: Arc<Counts>,
    /// The longest step since the room began (µs).
    pub longest_us: AtomicU64,
    /// The longest step in the last whole [`WORST_OVER`], and in the one under way (µs).
    worst_was_us: AtomicU64,
    worst_now_us: AtomicU64,
    /// When its thread last finished a tick, or made its game, or before that when the room was
    /// opened ([`now_us`]).
    ticked_us: AtomicU64,
    /// Its game is made: from then on its thread has ticks to finish.
    made: AtomicBool,
    /// Found stalled, and not yet seen ticking again.
    stalled: AtomicBool,
    over: AtomicBool,
}

/// One of a room's counts.
type Pick = fn(&RoomCounts) -> &AtomicU64;

impl Gauge {
    fn new(all: Arc<Counts>) -> Self {
        Self { all, ticked_us: AtomicU64::new(now_us()), ..Self::default() }
    }

    /// `n` more of one of the room's counts: the room's own, and the sum over all rooms. Two
    /// atomics, and neither a lock nor the heap.
    fn add(&self, which: Pick, n: u64) {
        if n > 0 {
            which(&self.counts).fetch_add(n, Ordering::Relaxed);
            which(&self.all.rooms).fetch_add(n, Ordering::Relaxed);
        }
    }

    /// The longest a step took lately: over the last whole [`WORST_OVER`] and what there has
    /// been of this one, so a slow tick shows at once and for at least that long (µs).
    pub fn worst_us(&self) -> u64 {
        self.worst_was_us.load(Ordering::Relaxed).max(self.worst_now_us.load(Ordering::Relaxed))
    }

    /// The room's thread has made its game, and starts to tick: a stall is counted from here.
    fn made(&self) {
        self.ticked_us.store(now_us(), Ordering::Release);
        self.made.store(true, Ordering::Release);
    }

    /// The room's thread finished a tick whose work took `took`, of the `period` a tick lasts;
    /// `turn`: a [`WORST_OVER`] ends with it.
    fn ticked(&self, took: Duration, period: Duration, turn: bool) {
        let us = took.as_micros() as u64;
        self.longest_us.fetch_max(us, Ordering::Relaxed);
        let worst = self.worst_now_us.fetch_max(us, Ordering::Relaxed).max(us);
        if turn {
            self.worst_was_us.store(worst, Ordering::Relaxed);
            self.worst_now_us.store(0, Ordering::Relaxed);
        }
        self.add(|c| &c.overran, u64::from(took > period));
        self.ticked_us.store(now_us(), Ordering::Release);
        if self.stalled.load(Ordering::Relaxed) && self.stalled.swap(false, Ordering::AcqRel) {
            up(&self.all.server.rooms_recovered);
        }
    }

    /// Whether its thread has gone `after` µs without finishing a tick, as of `now` (or
    /// [`STARTING`], if that is longer, without so much as making its game). The first to find
    /// it so counts it, once for each time it stalls.
    fn stalled(&self, now: u64, after: u64) -> bool {
        // (Read first: a room made between the two reads is judged by its new time and the
        // longer allowance, never by its old time and the shorter.)
        let after =
            if self.made.load(Ordering::Acquire) { after } else { after.max(STARTING.as_micros() as u64) };
        let stalled = !self.over.load(Ordering::Acquire)
            && now.saturating_sub(self.ticked_us.load(Ordering::Acquire)) > after;
        if stalled && !self.stalled.swap(true, Ordering::AcqRel) {
            up(&self.all.server.rooms_stalled);
        }
        stalled
    }

    /// Reported stalled, and not seen to tick since.
    pub fn is_stalled(&self) -> bool {
        self.stalled.load(Ordering::Relaxed) && !self.over.load(Ordering::Acquire)
    }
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
    /// What the room says of its salt while it keeps it ([`commitment`]): told to each player
    /// as they sit, and to anyone who asks how the server is doing.
    pub commit: Arc<str>,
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
            commit: self.commit.clone(),
        }
    }
}

impl<L: Line> Handle<L> {
    /// A room's two lanes, and the room's end of them.
    fn lanes(code: String, private: bool, by: Option<IpAddr>, all: Arc<Counts>) -> (Self, Mail<L>) {
        let ((door, at_door), (inbox, in_box)) = (channel(), sync_channel(INBOX));
        let gauge = Arc::new(Gauge::new(all));
        let commit = "".into();
        (Self { code, private, by, door, inbox, gauge, commit }, Mail { door: at_door, inbox: in_box })
    }

    /// A datagram of `from`'s, for the room. False if the room has gone. With [`INBOX`] waiting
    /// already it is dropped, and counted.
    pub fn hear(&self, from: Seating, datagram: L::Datagram, at: Instant) -> bool {
        match self.inbox.try_send(Heard { from, datagram, at }) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.gauge.add(|c| &c.inbox_full, 1);
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// `who`'s line has ended. However full the room's hands are, it hears this. Their seat is
    /// kept for them a while if seats are ([`Game::HOLD_SECS`]), unless it ended `for_good`:
    /// they said they were leaving, or were never told they had a seat.
    pub fn leave(&self, who: Seating, for_good: bool) {
        let _ = self.door.send(Door::Leave { who, for_good });
    }

    /// Takes `seat` back for whoever shows its `token`, on `line`: the same seat and the same
    /// player in the game, on a new sitting. `None` if the seat is not kept for that token (it
    /// never was, or was and has been given up), or the room has closed. Given up on before the
    /// room answers, the seat goes back to being kept.
    pub async fn back(&self, line: L, seat: usize, token: Token) -> Option<Sat> {
        let (answer, sat) = oneshot::channel();
        self.door.send(Door::Back { line, seat, token, answer }).ok()?;
        let mut asked = Asked { room: self, seat: sat, answered: false, for_good: false };
        let who = (&mut asked.seat).await.ok().flatten();
        asked.answered = true;
        who
    }
}

#[cfg(test)]
impl Handle {
    /// A room with nobody behind it, and what it is told of each leave (`for_good`), in order:
    /// for the session's tests.
    pub(crate) fn told_of_leaving() -> (Self, impl FnMut() -> Option<bool>) {
        let (room, mail) = Self::lanes("test".into(), true, None, Arc::default());
        (room, move || match mail.door.try_recv() {
            Ok(Door::Leave { for_good, .. }) => Some(for_good),
            _ => None,
        })
    }

    pub(crate) fn sitting(seat: usize) -> Seating {
        Seating { seat, sitting: 1 }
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
    pub async fn join(self, line: L) -> Option<(Handle<L>, Sat)> {
        let (answer, seat) = oneshot::channel();
        if self.room.door.send(Door::Join { line, answer }).is_err() {
            return None;
        }
        let mut asked = Asked { room: &self.room, seat, answered: false, for_good: true };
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
    seat: oneshot::Receiver<Option<Sat>>,
    answered: bool,
    /// Whether a seat given all the same is given up (a newcomer's), or kept as it was (one
    /// being taken back: its player still has the token).
    for_good: bool,
}

impl<L: Line> Drop for Asked<'_, L> {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        // From here the room can't answer (it takes the seat back itself when it tries); an
        // answer it had already given is read here, and the seat given back.
        self.seat.close();
        if let Ok(Some((who, _))) = self.seat.try_recv() {
            self.room.leave(who, self.for_good);
        }
    }
}

/// Why nobody could be seated.
#[derive(Debug, PartialEq, Eq)]
pub enum Full {
    Room,
    Server,
    /// Their address has open all the rooms it may have by a code.
    Share,
    /// Their address has opened its share of rooms for now: it may open one again in this
    /// many seconds.
    Pace(u32),
    /// Their address has as many seats kept for lines that went as it may have ([`KeptFor`]):
    /// one is free again within this many seconds.
    Kept(u32),
    /// The room they asked for is stalled ([`STALLED`]): it answers nobody. Or they asked for
    /// anyone's, the only seats free are in stalled rooms, and no more rooms may be opened.
    Stalled,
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
    /// Seats one address may have kept for lines that went before it is seated nowhere new:
    /// as many as it may have connections.
    kept_share: u32,
    /// The seats kept now, by address: every room adds its own.
    kept: Arc<KeptFor>,
    bots: bool,
    /// How long a seat is kept for a player whose line has gone ([`Game::HOLD_SECS`], unless
    /// the server was told otherwise).
    pub hold: Duration,
    /// Where seeds, salts and names are drawn: the operating system.
    random: Source,
    /// How long a room with nobody in it is kept.
    empty: Duration,
    /// The rooms that have closed, the last [`REVEALED`] of them: what each said of its salt
    /// while it was open, and the salt.
    revealed: Told,
    /// What the server counts: every room adds its own to it.
    pub counts: Arc<Counts>,
    /// Whether the server is stopping: every seated session watches it.
    pub tide: Arc<watch::Sender<Tide>>,
    /// Sessions seated and playing now.
    pub playing: Arc<AtomicUsize>,
    /// Where every room's match is written down, if they are ([`crate::Config::tapes`]).
    pub tapes: Option<Tapes>,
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
            kept_share: limits.per_address.max(1),
            kept: Arc::new(KeptFor { loopback_excepted: limits.loopback_excepted, ..KeptFor::default() }),
            bots,
            hold: Duration::from_secs(u64::from(G::HOLD_SECS)),
            random,
            empty: EMPTY,
            revealed: Arc::default(),
            counts: Arc::default(),
            tide: Arc::new(watch::channel(Tide::Up).0),
            playing: Arc::default(),
            tapes: None,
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
    ///
    /// Where seats are kept for lines that went ([`Game::HOLD_SECS`]), an address with its share
    /// of seats kept is seated nowhere new until one of them is free ([`KeptFor`]).
    pub fn find(&self, code: &str, from: IpAddr) -> Result<Kept, Full> {
        self.find_at(code, from, Instant::now())
    }

    fn find_at(&self, code: &str, from: IpAddr, now: Instant) -> Result<Kept, Full> {
        let from = from.to_canonical();
        let by = (!code.is_empty() && !(from.is_loopback() && self.loopback_excepted)).then(|| whose(from));
        if let Some(theirs) = self.kept.whose(Some(from))
            && self.kept.count(theirs) >= self.kept_share
        {
            // (No later than the whole hold: when the oldest of them is given up is the room's
            // to know, and a page that asks again sooner is told the same.)
            return Err(Full::Kept((self.hold.as_secs_f64().ceil() as u32).max(1)));
        }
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
        // A room whose thread has stopped ticking would answer nobody: it is offered to nobody.
        // (It still counts as one of the rooms there may be: its thread is still there.)
        let (at, after) = (now_us(), Self::stalled_after());
        let stalled = |r: &Handle| r.gauge.stalled(at, after);
        let room = if code.is_empty() {
            rooms
                .values()
                .filter(|r| !r.private && taken(r) < G::SEATS && !stalled(r))
                .max_by_key(|r| taken(r))
        } else {
            let r = rooms.get(code);
            if r.is_some_and(stalled) {
                return Err(Full::Stalled);
            }
            if r.is_some_and(|r| taken(r) >= G::SEATS) {
                return Err(Full::Room);
            }
            r
        };
        let room = match room {
            Some(r) => r.clone(),
            // No more may be opened. If a room for anyone has a seat and is only stalled, that is
            // why they are turned away: the server is not full, and a count that said so would
            // send whoever runs it for more machines and not to the game that hung.
            None if rooms.len() >= self.most => {
                let hung = |r: &Handle| !r.private && taken(r) < G::SEATS && stalled(r);
                return Err(if code.is_empty() && rooms.values().any(hung) {
                    Full::Stalled
                } else {
                    Full::Server
                });
            }
            None => {
                if let Some(by) = by {
                    let held = rooms.values().filter(|r| r.by == Some(by)).count();
                    if held >= share {
                        return Err(Full::Share);
                    }
                    if let Some(o) = openers.get(&by).filter(|o| o.opens < 1.0) {
                        let wait = (1.0 - o.opens) * EMPTY.as_secs_f64() / share as f64;
                        // (In whole seconds, and not one more for a hair's breadth over.)
                        return Err(Full::Pace((((wait * 1e3).round() / 1e3).ceil() as u32).max(1)));
                    }
                }
                // Every die of the match follows from its seed, and its name is told to anyone:
                // so each is drawn from the operating system, and neither from the other. Nothing
                // a player can learn (when the server started, how many rooms it has made, what
                // they are called) says how a match will roll.
                let random = self.random;
                let name = |_| if code.is_empty() { name(random, rooms) } else { Some(code.to_string()) };
                // And its salt, which the game rolls its hidden things by, apart from both.
                let drawn = seed(random).and_then(|s| Some((s, name(s)?, salt(random)?)));
                let Some((seed, name, salt)) = drawn else {
                    // Never the clock instead: better no room than one whose dice can be worked out.
                    tracing::error!("the operating system gave no randomness: no room was opened");
                    up(&self.counts.server.no_randomness);
                    return Err(Full::Server);
                };
                let r = self.start(name, !code.is_empty(), by, seed, salt);
                rooms.insert(r.code.clone(), r.clone());
                if let Some(by) = by {
                    openers.entry(by).or_insert(Opener { opens: share as f64, at: now }).opens -= 1.0;
                }
                r
            }
        };
        Ok(Kept::of(room))
    }

    /// A room and its thread. The salt goes to that thread and nowhere else: the room's game
    /// has it, its tape if there is one, and once the room is over, whoever asks
    /// ([`revealed`](Self::revealed)). What is said of it meanwhile is its [`commitment`].
    fn start(&self, code: String, private: bool, by: Option<IpAddr>, seed: u64, salt: Salt) -> Handle {
        let (mut handle, mail) = Handle::lanes(code, private, by, self.counts.clone());
        handle.commit = commitment(&salt).into();
        let (g, bots, hold, random) = (handle.gauge.clone(), self.bots, self.hold, self.random);
        let (empty, commit, revealed) = (self.empty, handle.commit.clone(), self.revealed.clone());
        let kept = self.kept.clone();
        let reel = self.tapes.as_ref().map(Tapes::reel);
        up(&self.counts.server.rooms_opened);
        let run = move || {
            // Whatever ends it, a room that is over is seen to be, and counted by how it ended: a
            // panic in a game closes that room and no other.
            // And its salt is told: the match is done, and nothing is left to roll by it.
            struct Over(Arc<Gauge>, Told, Arc<str>, Salt);
            impl Drop for Over {
                fn drop(&mut self) {
                    if thread::panicking() {
                        up(&self.0.all.server.rooms_failed);
                    }
                    self.0.over.store(true, Ordering::Release);
                    reveal(&self.1, self.2.clone(), &self.3);
                }
            }
            let _over = Over(g.clone(), revealed, commit, salt);
            let room = Room::salted(seed, salt, bots, reel.is_some());
            let table = Table::<G, Connection>::keeping(room, hold, random).charging(kept).taping(reel);
            g.made();
            run(table, &mail, &g, empty);
        };
        if let Err(e) = thread::Builder::new().name(format!("room {}", handle.code)).spawn(run) {
            tracing::error!("no thread for a room: {e}");
            up(&self.counts.server.rooms_failed);
            handle.gauge.over.store(true, Ordering::Release);
        }
        handle
    }

    /// The room called `code`, if there is one: nobody is kept a seat in it, and none is opened.
    pub fn get(&self, code: &str) -> Option<Handle> {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.rooms.get(code).filter(|r| !r.gauge.over.load(Ordering::Acquire)).cloned()
    }

    pub fn list(&self) -> Vec<Handle> {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.rooms.values().filter(|r| !r.gauge.over.load(Ordering::Acquire)).cloned().collect()
    }

    /// How long without a tick is a stall, in µs: [`STALLED`], or four ticks of a game slower
    /// than that.
    fn stalled_after() -> u64 {
        let ticks = Duration::from_secs_f64(4.0 / f64::from(G::TICK_HZ.max(1)));
        STALLED.max(ticks).as_micros() as u64
    }

    /// Looks at every room's last tick, and returns how many are stalled now. One found so for
    /// the first time is counted and said in the log. The server looks every second; nothing is
    /// done to the room or to anyone in it.
    pub fn watch(&self) -> usize {
        let (at, after) = (now_us(), Self::stalled_after());
        let mut n = 0;
        for r in self.list() {
            let known = r.gauge.is_stalled();
            if r.gauge.stalled(at, after) {
                n += 1;
                if !known {
                    tracing::warn!(room = %r.code, "a room's thread has stopped ticking: nobody is put in it");
                }
            }
        }
        n
    }

    /// The rooms that have closed, oldest first, the last [`REVEALED`] of them: what each said
    /// of its salt while it was open ([`Handle::commit`]), and the salt, both in hex. A room
    /// still open is never here.
    pub fn revealed(&self) -> Vec<(String, String)> {
        let told = self.revealed.lock().unwrap_or_else(|e| e.into_inner());
        told.iter().map(|(commit, salt)| (commit.to_string(), salt.clone())).collect()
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

/// A match's salt: sixteen bytes of `random`, and nothing else.
fn salt(random: Source) -> Option<Salt> {
    let mut b = [0; 16];
    random(&mut b).then(|| Salt::new(b))
}

/// A room is over, and its salt is told with what it said of it: the oldest told goes, past
/// [`REVEALED`].
fn reveal(told: &Told, commit: Arc<str>, salt: &Salt) {
    let mut told = told.lock().unwrap_or_else(|e| e.into_inner());
    if told.len() >= REVEALED {
        told.pop_front();
    }
    told.push_back((commit, crate::hex(&salt.bytes())));
}

/// What a room says of its salt while the match is played: SHA-256 of its sixteen bytes, in
/// hex. It says nothing of the salt that can be used, and no other salt has it: whoever is
/// told it as they sit can hold the salt the server tells afterwards to it, and then every
/// roll they saw to the salt.
pub fn commitment(salt: &Salt) -> String {
    use sha2::Digest;
    crate::hex(&sha2::Sha256::digest(salt.bytes()))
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
    /// How long a seat is kept for a player whose line has gone. Nothing: it is freed at once.
    hold: Duration,
    random: Source,
    /// The token each seat's player was given, while it is theirs.
    tokens: Vec<Option<Token>>,
    /// Seats kept for players whose lines have gone, and until when.
    kept: Vec<Option<Instant>>,
    /// Whose share each seat is charged to if it is kept: the address its line was last at.
    from: Vec<Option<IpAddr>>,
    /// Whose share each kept seat is charged to now, until it is let go.
    charged: Vec<Option<IpAddr>>,
    /// The seats kept, by address, over every room.
    kept_for: Arc<KeptFor>,
    /// What the room had counted when its counts were last brought up to date outside it.
    told: Stats,
    began: Instant,
    /// Where the room's tape goes, if its match is written down.
    reel: Option<Reel>,
}

impl<G: Game, L: Line> Table<G, L> {
    #[cfg(test)]
    fn new(room: Room<G>) -> Self {
        Self::keeping(room, Duration::from_secs(u64::from(G::HOLD_SECS)), os)
    }

    /// A table whose seats are kept for `hold` after their lines go, with tokens from `random`.
    fn keeping(room: Room<G>, hold: Duration, random: Source) -> Self {
        Self {
            room,
            lines: (0..G::SEATS).map(|_| None).collect(),
            sittings: vec![0; G::SEATS],
            gone: vec![false; G::SEATS],
            hold,
            random,
            tokens: vec![None; G::SEATS],
            kept: vec![None; G::SEATS],
            from: vec![None; G::SEATS],
            charged: vec![None; G::SEATS],
            kept_for: Arc::default(),
            told: Stats::default(),
            began: Instant::now(),
            reel: None,
        }
    }

    /// What the room writes of its match ([`Room::taped`]) is handed to `reel` as it goes.
    fn taping(mut self, reel: Option<Reel>) -> Self {
        self.reel = reel;
        self
    }

    /// The seats this table keeps are counted in `kept_for`, by address.
    fn charging(mut self, kept_for: Arc<KeptFor>) -> Self {
        self.kept_for = kept_for;
        self
    }

    /// `seat` is kept no longer (taken back, or given up): nor charged to anyone.
    fn unkeep(&mut self, seat: usize) {
        self.kept[seat] = None;
        if let Some(whose) = self.charged[seat].take() {
            self.kept_for.moved(whose, false);
        }
    }

    fn us(&self, t: Instant) -> u64 {
        t.saturating_duration_since(self.began).as_micros() as u64
    }

    /// Whether `who` is the one sitting in their seat now.
    fn sits(&self, who: Seating) -> bool {
        self.sittings.get(who.seat) == Some(&who.sitting)
    }

    /// `seat`'s datagrams are made no larger than `line` carries, which is asked once, here: a
    /// line that takes less than the kit's largest was sent those and took none of them.
    fn fit(&mut self, seat: usize, line: &L, gauge: &Gauge) {
        if let Some(most) = line.limit()
            && most < MAX_DATAGRAM
        {
            self.room.limit(seat, most);
            gauge.add(|c| &c.seated_narrow, 1);
        }
    }

    /// Takes in what is waiting: who came and went first, then what those seated sent. False once
    /// nobody is left who could ever ask to come in.
    fn hear(&mut self, mail: &Mail<L>, gauge: &Gauge) -> bool {
        loop {
            match mail.door.try_recv() {
                Ok(Door::Join { line, answer }) => {
                    let who = self.room.join().map(|seat| {
                        self.sittings[seat] = self.sittings[seat].wrapping_add(1);
                        self.from[seat] = self.kept_for.whose(line.address());
                        self.fit(seat, &line, gauge);
                        self.lines[seat] = Some(line);
                        // With no token there is no taking a seat back, so none is kept: if the
                        // operating system gives no randomness, a lost line is a leave, as ever.
                        self.tokens[seat] = if self.hold.is_zero() { None } else { Token::draw(self.random) };
                        (Seating { seat, sitting: self.sittings[seat] }, self.tokens[seat])
                    });
                    gauge.add(if who.is_some() { |c| &c.seated } else { |c| &c.found_full }, 1);
                    // Counted before they are told, so the seat kept for them is never neither.
                    gauge.people.store(self.room.people(), Ordering::Release);
                    if answer.send(who).is_err()
                        && let Some((who, _)) = who
                    {
                        self.leave(who, true, Instant::now(), gauge); // they left while they waited
                    }
                }
                Ok(Door::Back { line, seat, token, answer }) => {
                    let who = self.back(line, seat, &token, gauge);
                    if answer.send(who).is_err()
                        && let Some((who, _)) = who
                    {
                        // Gone again before they heard: kept again, for whoever has the token.
                        self.leave(who, false, Instant::now(), gauge);
                    }
                }
                Ok(Door::Leave { who, for_good }) => self.leave(who, for_good, Instant::now(), gauge),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
        // (Counted here and added once: each count is the room's and the server's, and the
        // server's is one every room's thread writes.)
        let (mut heard, mut late) = (0, 0);
        while let Ok(Heard { from, datagram, at }) = mail.inbox.try_recv() {
            // (A packet that isn't one is counted by the room, and is nothing worse.)
            if self.sits(from) {
                let _ = self.room.receive(from.seat, &datagram, self.us(at));
                heard += 1;
            } else {
                late += 1;
            }
        }
        gauge.add(|c| &c.datagrams_in, heard);
        gauge.add(|c| &c.after_leaving, late);
        gauge.people.store(self.room.people(), Ordering::Release);
        true
    }

    /// `who`'s line has ended, if they are still the one in their seat: word that comes after
    /// the seat was freed and taken again is about someone who has already gone. The seat is
    /// freed, or, if seats are kept here and it did not end `for_good`, kept for them from `now`.
    fn leave(&mut self, who: Seating, for_good: bool, now: Instant, gauge: &Gauge) {
        if !self.sits(who) {
            return;
        }
        let seat = who.seat;
        if self.lines[seat].take().is_some() {
            if !for_good && self.keep(seat, now, gauge) {
                return;
            }
            self.free(seat, gauge, |c| &c.left);
        } else if for_good && self.kept[seat].is_some() {
            // Already kept (the room found the line gone before this word of it came), and now
            // known to have been meant: there is nobody to keep it for.
            self.free(seat, gauge, |c| &c.left);
        }
    }

    /// Keeps `seat` for its player, whose line has just gone, if seats are kept here and they
    /// have the token to take it back with. False if it is not kept.
    fn keep(&mut self, seat: usize, now: Instant, gauge: &Gauge) -> bool {
        if self.hold.is_zero() || self.tokens[seat].is_none() {
            return false;
        }
        self.kept[seat] = Some(now + self.hold);
        if self.charged[seat].is_none()
            && let Some(whose) = self.from[seat]
        {
            self.charged[seat] = Some(whose);
            self.kept_for.moved(whose, true);
        }
        self.room.hold(seat);
        gauge.add(|c| &c.seats_kept, 1);
        true
    }

    /// `seat` is nobody's: its player has left the game, and its token opens nothing. Counted
    /// under `why`, and only once the people in the room are one fewer for whoever reads both:
    /// nobody sees that a player left and is still counted in.
    fn free(&mut self, seat: usize, gauge: &Gauge, why: Pick) {
        self.room.leave(seat);
        self.unkeep(seat);
        (self.lines[seat], self.tokens[seat], self.from[seat]) = (None, None, None);
        gauge.people.store(self.room.people(), Ordering::Release);
        gauge.add(why, 1);
    }

    /// Whoever shows `seat`'s token takes it to `line`: a new sitting, so nothing of the old
    /// line's is taken for theirs, and the same player in the game. The token proves it whether
    /// or not the old line has been found gone yet (its page saw it go first, or the player
    /// changed network and the old one is still timing out): that one is closed. A wrong token
    /// changes nothing, however often it is tried: the seat stays kept, and its player's.
    fn back(&mut self, line: L, seat: usize, token: &Token, gauge: &Gauge) -> Option<Sat> {
        let theirs = self.tokens.get(seat).copied().flatten().filter(|t| t.same(token));
        if theirs.is_none() || !self.room.back(seat) {
            gauge.add(|c| &c.back_refused, 1);
            return None;
        }
        // (Charged from here to wherever they are now: a player who changed network is at
        // another address.)
        self.from[seat] = self.kept_for.whose(line.address());
        self.fit(seat, &line, gauge);
        if let Some(old) = self.lines[seat].replace(line) {
            old.close();
        }
        self.unkeep(seat);
        self.sittings[seat] = self.sittings[seat].wrapping_add(1);
        gauge.add(|c| &c.seats_taken_back, 1);
        Some((Seating { seat, sitting: self.sittings[seat] }, theirs))
    }

    /// A step, and what goes out after it.
    fn step(&mut self, gauge: &Gauge) {
        self.step_at(Instant::now(), gauge);
    }

    fn step_at(&mut self, at: Instant, gauge: &Gauge) {
        // A seat kept long enough for someone who has not come back is given up, as it used to
        // be the moment their line went.
        for seat in 0..self.kept.len() {
            if self.kept[seat].is_some_and(|until| at >= until) {
                self.free(seat, gauge, |c| &c.seats_given_up);
            }
        }
        self.room.step();
        let now = self.us(at);
        let Self { room, lines, gone, .. } = self;
        room.send(now, &mut |seat, b| {
            let Some(line) = &lines[seat] else { return };
            match line.send(b) {
                Sent::Went => {}
                Sent::Crowded => gauge.add(|c| &c.send_crowded, 1),
                Sent::TooLarge => gauge.add(|c| &c.send_too_large, 1),
                Sent::Refused => gauge.add(|c| &c.send_refused, 1),
                Sent::Gone => gone[seat] = true,
            }
        });
        // A line that has gone is a player who has: the seat is free, or kept for them if seats
        // are, whether or not word of their leaving ever comes. One that is only quiet, or slow,
        // keeps its seat and its line: nothing here looks at how long since a player last spoke.
        for seat in 0..self.gone.len() {
            if std::mem::take(&mut self.gone[seat]) {
                self.lines[seat] = None;
                if !self.keep(seat, at, gauge) {
                    self.free(seat, gauge, |c| &c.seats_swept);
                }
            }
        }
        // What the room wrote of this step is on its way to a file, or waits for the next.
        if let Some(reel) = &self.reel {
            reel.turn(&mut self.room);
        }
        let room = &self.room;
        gauge.people.store(room.people(), Ordering::Release);
        gauge.add(|c| &c.ticks, 1);
        // The room's own counts are brought up to date outside it once a tick, here.
        tell(room.stats(), &self.told, gauge);
        self.told = *room.stats();
    }
}

impl<G: Game, L: Line> Drop for Table<G, L> {
    /// A room that ends (closed, or its game panicked) keeps no seat, and is charged for none.
    /// Its tape ends with it.
    fn drop(&mut self) {
        (0..self.kept.len()).for_each(|seat| self.unkeep(seat));
        if let Some(reel) = self.reel.take() {
            reel.close(&mut self.room, thread::panicking());
        }
    }
}

/// Adds to the counts outside what a room has counted since it last `told`: each to its own.
fn tell(now: &Stats, told: &Stats, gauge: &Gauge) {
    let each: [(u64, Pick); 17] = [
        (now.datagrams - told.datagrams, |c| &c.datagrams_out),
        (now.bytes - told.bytes, |c| &c.bytes_out),
        (now.records - told.records, |c| &c.records_out),
        (now.records_whole - told.records_whole, |c| &c.records_whole),
        (now.own_whole - told.own_whole, |c| &c.own_whole),
        (now.malformed - told.malformed, |c| &c.malformed),
        (now.inputs_late - told.inputs_late, |c| &c.inputs_late),
        (now.inputs_ahead - told.inputs_ahead, |c| &c.inputs_ahead),
        (now.acts_out_of_window - told.acts_out_of_window, |c| &c.acts_out_of_window),
        (now.acts_deferred - told.acts_deferred, |c| &c.acts_deferred),
        (now.events_dropped - told.events_dropped, |c| &c.events_dropped),
        (now.event_gaps - told.event_gaps, |c| &c.event_gaps),
        (now.retold_dropped - told.retold_dropped, |c| &c.retold_dropped),
        (now.events_held - told.events_held, |c| &c.events_held),
        (now.records_held - told.records_held, |c| &c.records_held),
        (now.ticks_held - told.ticks_held, |c| &c.ticks_held),
        (now.tape_broken - told.tape_broken, |c| &c.tapes_broken),
    ];
    each.into_iter().for_each(|(n, which)| gauge.add(which, n));
}

/// A room's thread: what came in, a step, what goes out, and sleep until the next. It ends, and
/// is counted by which, when nobody has been in it for `empty` or the server that kept it has gone.
fn run<G: Game, L: Line>(mut table: Table<G, L>, mail: &Mail<L>, gauge: &Gauge, empty: Duration) {
    let period = Duration::from_secs_f64(1.0 / f64::from(G::TICK_HZ));
    let mut empty_since = Instant::now();
    let mut next = Instant::now() + period;
    let mut window = Instant::now();
    loop {
        if !table.hear(mail, gauge) {
            return up(&gauge.all.server.rooms_closed_server_gone);
        }
        if table.room.people() > 0 {
            empty_since = Instant::now();
        } else if empty_since.elapsed() > empty && gauge.coming.load(Ordering::Acquire) == 0 {
            return up(&gauge.all.server.rooms_closed_empty);
        }

        let start = Instant::now();
        table.step(gauge);
        let now = Instant::now();
        let turn = now.saturating_duration_since(window) >= WORST_OVER;
        if turn {
            window = now;
        }
        gauge.ticked(now - start, period, turn);

        if now > next {
            gauge.add(|c| &c.late, 1);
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
        /// What it says became of each datagram, while it is not cut.
        says: Arc<Mutex<Sent>>,
        /// Closed by the room: its player is on another.
        closed: Arc<AtomicBool>,
        /// The address at its other end, if the test gives it one.
        at: Option<IpAddr>,
        /// The largest datagram it says it carries, if the test gives it one, and the largest
        /// it was sent.
        takes: Option<usize>,
        largest: Arc<AtomicUsize>,
    }

    impl Wire {
        fn at(at: IpAddr) -> Self {
            Self { at: Some(at), ..Self::default() }
        }
    }

    impl Line for Wire {
        type Datagram = Vec<u8>;

        fn send(&self, datagram: &[u8]) -> Sent {
            self.sent.fetch_add(1, Ordering::Relaxed);
            self.largest.fetch_max(datagram.len(), Ordering::Relaxed);
            if self.cut.load(Ordering::Relaxed) {
                return Sent::Gone;
            }
            *self.says.lock().unwrap()
        }

        fn limit(&self) -> Option<usize> {
            self.takes
        }

        fn close(&self) {
            self.closed.store(true, Ordering::Relaxed);
        }

        fn address(&self) -> Option<IpAddr> {
            self.at
        }
    }

    /// A room with no thread: the test is its clock.
    struct Desk {
        room: Handle<Wire>,
        mail: Mail<Wire>,
        table: Table<Toy, Wire>,
        /// The token each seat's player was given, as they keep it.
        tokens: BTreeMap<usize, Token>,
    }

    impl Desk {
        fn new() -> Self {
            Self::keeping(Duration::ZERO)
        }

        /// A desk whose seats are kept for `hold` after their lines go.
        fn keeping(hold: Duration) -> Self {
            let (room, mail) = Handle::lanes("desk".into(), true, None, Arc::default());
            Self { room, mail, table: Table::keeping(Room::new(7, false), hold, os), tokens: BTreeMap::new() }
        }

        fn hear(&mut self) {
            assert!(self.table.hear(&self.mail, &self.room.gauge));
        }

        /// Someone comes in on `line`, as [`Handle::join`] asks, and is answered.
        fn sit(&mut self, line: &Wire) -> Option<Seating> {
            let (answer, mut seat) = oneshot::channel();
            self.room.door.send(Door::Join { line: line.clone(), answer }).unwrap();
            self.hear();
            let sat: Option<Sat> = seat.try_recv().unwrap();
            self.tokens.extend(sat.and_then(|(who, token)| Some((who.seat, token?))));
            sat.map(|(who, _)| who)
        }

        /// Someone shows `token` for `seat` on `line`, as [`Handle::back`] asks, and is answered.
        fn back(&mut self, line: &Wire, seat: usize, token: Token) -> Option<Seating> {
            let (answer, mut sat) = oneshot::channel();
            self.room.door.send(Door::Back { line: line.clone(), seat, token, answer }).unwrap();
            self.hear();
            sat.try_recv().unwrap().map(|(who, _)| who)
        }

        /// A step at `secs` on the test's own clock.
        fn step_at(&mut self, secs: f64) {
            self.table.step_at(self.table.began + Duration::from_secs_f64(secs), &self.room.gauge);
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
        desk.room.leave(who, false);
        desk.hear();
        // Every one of them is accounted for: taken up, or counted as dropped for want of room.
        let c = &desk.room.gauge.counts;
        assert_eq!((count(&c.datagrams_in), count(&c.inbox_full)), (INBOX as u64, 500));
        assert_eq!(count(&desk.room.gauge.all.rooms.inbox_full), 500, "and in the server's sum");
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
        desk.room.leave(first, false);
        desk.hear();
        assert_eq!(desk.people(), 1, "a leave from before unseated who sits there now");
        assert!(desk.table.lines[second.seat].is_some());
        assert_eq!(desk.table.room.stats().malformed, 0, "a datagram from before was taken as theirs");
        assert_eq!(count(&desk.room.gauge.counts.after_leaving), 1, "and it was counted as what it was");
        // Their own words are still theirs.
        desk.room.hear(second, vec![0xFF; 3], Instant::now());
        desk.hear();
        assert_eq!(desk.table.room.stats().malformed, 1);
        desk.room.leave(second, false);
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
        // One seat swept, once, and nobody counted as having left: the quiet one cost nothing.
        let c = desk.room.gauge.clone();
        let c = &c.counts;
        assert_eq!((count(&c.seats_swept), count(&c.left), count(&c.seated)), (1, 0, 2));
        // Word of their leaving, come late, is not a second going.
        desk.room.leave(a, false);
        desk.hear();
        assert_eq!((count(&c.seats_swept), count(&c.left)), (1, 0));
    }

    fn count(c: &AtomicU64) -> u64 {
        c.load(Ordering::Relaxed)
    }

    const HOLD: Duration = Duration::from_secs(20);

    #[test]
    fn a_line_cut_and_back_inside_the_hold_has_its_seat_and_a_stranger_with_no_token_has_not() {
        let mut desk = Desk::keeping(HOLD);
        let (first, other) = (Wire::default(), Wire::default());
        let (who, by) = (desk.sit(&first).unwrap(), desk.sit(&other).unwrap());
        let (token, theirs) = (desk.tokens[&who.seat], desk.tokens[&by.seat]);
        assert!(!token.same(&theirs), "two seats were given one token");
        desk.step_at(1.0);
        // The line goes, with no word. The seat is not freed: it is kept, and its player is
        // still in the game, as they were.
        first.cut.store(true, Ordering::Relaxed);
        desk.step_at(2.0);
        let c = desk.room.gauge.clone();
        let read =
            |c: &Gauge| [&c.counts.seats_kept, &c.counts.seats_taken_back, &c.counts.back_refused].map(count);
        assert_eq!((desk.people(), read(&c)), (2, [1, 0, 0]));
        assert_eq!((count(&c.counts.seats_swept), count(&c.counts.left)), (0, 0));
        assert!(desk.table.room.away(who.seat) && desk.table.room.game().here[who.seat]);
        assert!(desk.table.lines[who.seat].is_none());
        // Word of the line's end coming after changes nothing: it is kept once, from when it went.
        desk.room.leave(who, false);
        desk.hear();
        assert_eq!(read(&c), [1, 0, 0]);
        // A stranger asks for the seat: with nothing of a token, with a guess, with the token of
        // the seat beside it. None gets it, as often as they try, and the seat stays kept.
        let stranger = Wire::default();
        let guesses = [Token([0; 16]), Token([0xA5; 16]), theirs];
        for k in 0..30 {
            assert_eq!(desk.back(&stranger, who.seat, guesses[k % 3]), None);
        }
        assert_eq!(desk.back(&stranger, Toy::SEATS + 3, token), None, "a seat there is not");
        assert_eq!(desk.back(&stranger, by.seat, token), None, "their token, for another's seat");
        assert_eq!((desk.people(), read(&c)), (2, [1, 0, 32]));
        assert!(desk.table.room.away(who.seat) && desk.table.lines[who.seat].is_none());
        assert!(desk.table.lines[by.seat].is_some() && !other.closed.load(Ordering::Relaxed));
        // Its player, on a new line, inside the hold: the same seat, a new sitting.
        desk.step_at(2.0 + HOLD.as_secs_f64() - 0.1);
        let second = Wire::default();
        let back = desk.back(&second, who.seat, token).expect("their own seat was not given back");
        assert_eq!(back.seat, who.seat);
        assert_ne!(back, who, "the old line's words would be taken for the new one's");
        assert_eq!((desk.people(), read(&c)), (2, [1, 1, 32]));
        assert!(!desk.table.room.away(who.seat) && desk.table.room.game().here[who.seat]);
        // They are sent to again, on the new line and not the old; and nothing gives the seat
        // up later: it is theirs as any seat is.
        let sent = (first.sent.load(Ordering::Relaxed), second.sent.load(Ordering::Relaxed));
        desk.step_at(2.0 + HOLD.as_secs_f64() + 5.0);
        desk.step_at(2.0 + HOLD.as_secs_f64() * 3.0);
        assert_eq!(first.sent.load(Ordering::Relaxed), sent.0);
        assert!(second.sent.load(Ordering::Relaxed) > sent.1);
        assert_eq!((desk.people(), count(&c.counts.seats_given_up)), (2, 0));
        // What the old line sent on its way out is nobody's.
        desk.room.hear(who, vec![0xFF; 3], Instant::now());
        desk.hear();
        assert_eq!((count(&c.counts.after_leaving), desk.table.room.stats().malformed), (1, 0));
    }

    /// Whoever reads that a player left, or was swept, or given up on, and then how many are
    /// in the room, never finds them still counted in: the count of why moves last.
    #[test]
    fn a_seat_freed_is_out_of_the_people_counted_by_the_time_its_count_moves() {
        let mut desk = Desk::keeping(HOLD);
        let g = desk.room.gauge.clone();
        let people = || g.people.load(Ordering::Acquire);
        let (first, second) = (desk.sit(&Wire::default()).unwrap(), desk.sit(&Wire::default()).unwrap());
        assert_eq!(people(), 2);
        // As the room's thread does it, part of the way through what is waiting at its door.
        desk.table.leave(first, true, Instant::now(), &g);
        assert_eq!((count(&g.counts.left), people()), (1, 1));
        desk.table.free(second.seat, &g, |c| &c.seats_given_up);
        assert_eq!((count(&g.counts.seats_given_up), people()), (1, 0));
    }

    /// A room's desk whose kept seats are charged where `rooms` counts them.
    fn desk_of(rooms: &Rooms<Toy>) -> Desk {
        let mut desk = Desk::keeping(rooms.hold);
        desk.table = Table::keeping(Room::new(7, false), rooms.hold, os).charging(rooms.kept.clone());
        desk
    }

    #[test]
    fn an_address_with_its_share_of_seats_kept_is_seated_nowhere_new_until_one_is_free() {
        let limits = Limits { loopback_excepted: false, per_address: 2, ..Limits::default() };
        let mut rooms = Rooms::<Toy>::new(4, false, limits);
        rooms.hold = HOLD;
        let mut desk = desk_of(&rooms);
        let now = Instant::now();
        let find = |from: u8| rooms.find_at("", ip(from), now).map(|_| ());
        // One address joins and cuts its line, over and over, a connection at a time: each
        // leaves a seat kept, with no connection to count it by.
        let mut theirs = vec![];
        for k in 0..2 {
            assert_eq!(find(1), Ok(()), "turned away with {k} seats kept");
            let line = Wire::at(ip(1));
            theirs.push(desk.sit(&line).unwrap());
            line.cut.store(true, Ordering::Relaxed);
            desk.step_at(1.0 + k as f64);
        }
        assert_eq!((desk.people(), rooms.kept.count(ip(1))), (2, 2));
        // Its share is kept: it is seated nowhere new, and told how long at most.
        assert_eq!(find(1), Err(Full::Kept(20)));
        // Nobody else is turned away for it: the server has room, and says so.
        assert_eq!(find(2), Ok(()));
        // Nor is anyone of theirs who comes back for a seat: that is what the seats are kept for.
        let (seat, token) = (theirs[0].seat, desk.tokens[&theirs[0].seat]);
        let again = Wire::at(ip(1));
        assert!(desk.back(&again, seat, token).is_some(), "their own seat was refused them");
        assert_eq!((rooms.kept.count(ip(1)), find(1)), (1, Ok(())));
        // Their line goes again, from another network this time: the seat is kept there.
        again.cut.store(true, Ordering::Relaxed);
        desk.step_at(4.0);
        assert!(desk.back(&Wire::at(ip(3)), seat, token).is_some());
        let moved = desk.table.lines[seat].clone().unwrap();
        moved.cut.store(true, Ordering::Relaxed);
        desk.step_at(5.0);
        assert_eq!((rooms.kept.count(ip(1)), rooms.kept.count(ip(3))), (1, 1));
        // The hold over, the seats are given up and charged to nobody.
        desk.step_at(6.0 + HOLD.as_secs_f64());
        assert_eq!((desk.people(), rooms.kept.count(ip(1)), rooms.kept.count(ip(3))), (0, 0, 0));
        assert!(rooms.kept.by.lock().unwrap().is_empty());
    }

    #[test]
    fn a_room_that_ends_is_charged_for_no_seat_and_this_machine_for_none_where_it_is_let_off() {
        let limits = Limits { loopback_excepted: false, per_address: 1, ..Limits::default() };
        let mut rooms = Rooms::<Toy>::new(4, false, limits);
        rooms.hold = HOLD;
        let mut desk = desk_of(&rooms);
        let line = Wire::at(ip(1));
        desk.sit(&line).unwrap();
        line.cut.store(true, Ordering::Relaxed);
        desk.step_at(1.0);
        assert_eq!(rooms.find_at("", ip(1), Instant::now()).map(|_| ()), Err(Full::Kept(20)));
        // The room closes (or its game panics) with the seat still kept.
        drop(desk);
        assert_eq!(rooms.find_at("", ip(1), Instant::now()).map(|_| ()), Ok(()));

        // The kit's own default lets this machine off every share, and this one too.
        let mut rooms = Rooms::<Toy>::new(4, false, Limits { per_address: 1, ..Limits::default() });
        rooms.hold = HOLD;
        let mut desk = desk_of(&rooms);
        let local = IpAddr::from([127, 0, 0, 1]);
        for k in 0..3 {
            let line = Wire::at(local);
            desk.sit(&line).unwrap();
            line.cut.store(true, Ordering::Relaxed);
            desk.step_at(1.0 + k as f64);
        }
        assert_eq!(desk.people(), 3);
        assert_eq!(rooms.find_at("", local, Instant::now()).map(|_| ()), Ok(()));
    }

    #[test]
    fn after_the_hold_the_seat_is_free_and_its_token_opens_nothing() {
        let mut desk = Desk::keeping(HOLD);
        let line = Wire::default();
        let who = desk.sit(&line).unwrap();
        let token = desk.tokens[&who.seat];
        line.cut.store(true, Ordering::Relaxed);
        desk.step_at(1.0);
        // Kept to the end of the hold, and not a tick past it.
        desk.step_at(1.0 + HOLD.as_secs_f64() - 0.05);
        assert!(desk.people() == 1 && desk.table.room.away(who.seat));
        desk.step_at(1.0 + HOLD.as_secs_f64());
        let c = desk.room.gauge.clone();
        assert_eq!(desk.people(), 0);
        assert_eq!(c.people.load(Ordering::Relaxed), 0, "and it is counted so outside");
        assert!(!desk.table.room.game().here[who.seat], "the game was not told they left");
        assert_eq!([&c.counts.seats_kept, &c.counts.seats_given_up, &c.counts.left].map(count), [1, 1, 0]);
        // Whoever comes for it now, token and all, is too late...
        assert_eq!(desk.back(&Wire::default(), who.seat, token), None);
        // ...and the seat is the next player's, who is someone else: the old token is not theirs.
        let next = desk.sit(&Wire::default()).unwrap();
        assert_eq!(next.seat, who.seat);
        assert!(!desk.tokens[&next.seat].same(&token));
        assert_eq!(desk.back(&Wire::default(), who.seat, token), None);
        assert_eq!((desk.people(), count(&c.counts.seats_taken_back)), (1, 0));
    }

    /// The twin of the two above: keeping seats removes nobody. A player is put on hold only by
    /// a line that has gone, and given up only after that and the whole hold: never for being
    /// slow, crowded or silent, for however long.
    #[test]
    fn a_line_that_is_only_slow_or_silent_is_never_put_on_hold_or_given_up() {
        let hold = Duration::from_secs(1);
        let mut desk = Desk::keeping(hold);
        let (quiet, slow) = (Wire::default(), Wire::default());
        let (a, b) = (desk.sit(&quiet).unwrap(), desk.sit(&slow).unwrap());
        // One says nothing at all; the other's line drops what it is sent, and then takes none.
        for tick in 0..60 * Toy::TICK_HZ {
            *slow.says.lock().unwrap() = [Sent::Crowded, Sent::TooLarge, Sent::Refused][tick as usize / 600];
            desk.step_at(f64::from(tick) / f64::from(Toy::TICK_HZ));
        }
        // A minute, sixty holds long: both are in their seats, on their lines, never away.
        let c = desk.room.gauge.clone();
        assert_eq!(desk.people(), 2);
        assert!(!desk.table.room.away(a.seat) && !desk.table.room.away(b.seat));
        assert!(desk.table.lines[a.seat].is_some() && desk.table.lines[b.seat].is_some());
        assert!(!quiet.closed.load(Ordering::Relaxed) && !slow.closed.load(Ordering::Relaxed));
        let moved = [&c.counts.seats_kept, &c.counts.seats_given_up, &c.counts.seats_swept, &c.counts.left];
        assert_eq!(moved.map(count), [0, 0, 0, 0]);
        // And a wrong token shown for a seat whose player is there does nothing to them.
        assert_eq!(desk.back(&Wire::default(), a.seat, Token([7; 16])), None);
        assert!(desk.table.lines[a.seat].is_some() && !quiet.closed.load(Ordering::Relaxed));
    }

    #[test]
    fn a_seat_is_kept_only_for_someone_who_could_come_back_for_it() {
        let mut desk = Desk::keeping(HOLD);
        let c = desk.room.gauge.clone();
        let read = |c: &Gauge| [&c.counts.seats_kept, &c.counts.left, &c.counts.seats_swept].map(count);
        // Someone who says they are leaving: gone at once, as before.
        let who = desk.sit(&Wire::default()).unwrap();
        desk.room.leave(who, true);
        desk.hear();
        assert_eq!((desk.people(), read(&c)), (0, [0, 1, 0]));
        // Someone whose line the room found gone first, and who then turns out to have meant it.
        let line = Wire::default();
        let who = desk.sit(&line).unwrap();
        line.cut.store(true, Ordering::Relaxed);
        desk.step_at(1.0);
        assert_eq!((desk.people(), read(&c)), (1, [1, 1, 0]));
        desk.room.leave(who, true);
        desk.hear();
        assert_eq!((desk.people(), read(&c)), (0, [1, 2, 0]));
        // With no randomness there is no token, so nothing to come back with: a lost line is a
        // leave, and the seat is never kept for nobody.
        fn none(_: &mut [u8]) -> bool {
            false
        }
        desk.table.random = none;
        let line = Wire::default();
        let (answer, mut sat) = oneshot::channel();
        desk.room.door.send(Door::Join { line: line.clone(), answer }).unwrap();
        desk.hear();
        assert!(matches!(sat.try_recv().unwrap(), Some((_, None))));
        line.cut.store(true, Ordering::Relaxed);
        desk.step_at(2.0);
        assert_eq!((desk.people(), read(&c)), (0, [1, 2, 1]));
        // And where seats are not kept (the default), none of this is: a line gone is a seat free.
        let mut desk = Desk::new();
        let line = Wire::default();
        let who = desk.sit(&line).unwrap();
        assert!(!desk.tokens.contains_key(&who.seat), "a token was given where no seat is kept");
        line.cut.store(true, Ordering::Relaxed);
        desk.step_at(1.0);
        assert_eq!((desk.people(), read(&desk.room.gauge)), (0, [0, 0, 1]));
    }

    #[test]
    fn a_player_back_before_their_old_line_is_found_gone_takes_the_seat_and_the_old_line_is_closed() {
        let mut desk = Desk::keeping(HOLD);
        let (old, new) = (Wire::default(), Wire::default());
        let who = desk.sit(&old).unwrap();
        let token = desk.tokens[&who.seat];
        desk.step_at(1.0);
        // Their page saw the line go and dialled again; here the old one still looks alive.
        let back = desk.back(&new, who.seat, token).expect("the token is theirs");
        assert!(old.closed.load(Ordering::Relaxed) && !new.closed.load(Ordering::Relaxed));
        assert_eq!((back.seat, desk.people()), (who.seat, 1));
        // The old session ends, and says so: it is about a sitting that is over.
        desk.room.leave(who, false);
        desk.hear();
        let c = &desk.room.gauge.counts;
        assert_eq!((desk.people(), count(&c.seats_kept), count(&c.left)), (1, 0, 0));
        assert!(desk.table.lines[who.seat].is_some() && !desk.table.room.away(who.seat));
    }

    #[test]
    fn a_token_is_told_as_hex_read_back_the_same_and_never_printed() {
        let t = Token::draw(os).unwrap();
        assert!(Token::parse(&t.hex()).unwrap().same(&t) && t.hex().len() == 32);
        assert!(!Token::draw(os).unwrap().same(&t));
        assert!(!format!("{t:?}").contains(&t.hex()[..6]));
        for not in ["", "zz", &t.hex()[1..], &format!("{}0", t.hex()), &"é".repeat(16)] {
            assert!(Token::parse(not).is_none(), "{not:?}");
        }
    }

    #[test]
    fn who_comes_and_goes_is_counted_and_adds_up_to_who_is_there() {
        let mut desk = Desk::new();
        let mut sat: Vec<Seating> = (0..Toy::SEATS).map(|_| desk.sit(&Wire::default()).unwrap()).collect();
        // One more than there are seats: told no, and counted so.
        assert_eq!(desk.sit(&Wire::default()), None);
        for who in sat.drain(..5) {
            desk.room.leave(who, false);
        }
        desk.hear();
        let c = &desk.room.gauge.counts;
        assert_eq!((count(&c.seated), count(&c.found_full), count(&c.left)), (Toy::SEATS as u64, 1, 5));
        assert_eq!(desk.people() as u64, count(&c.seated) - count(&c.left) - count(&c.seats_swept));
    }

    #[test]
    fn a_datagram_a_line_does_not_carry_is_counted_by_why_and_costs_nobody_their_seat() {
        let mut desk = Desk::new();
        let line = Wire::default();
        desk.sit(&line).unwrap();
        let c = desk.room.gauge.clone();
        let read = |c: &Gauge| {
            let c = &c.counts;
            (count(&c.send_crowded), count(&c.send_too_large), count(&c.send_refused))
        };
        // A line that takes everything: ten ticks, and nothing to count.
        (0..10).for_each(|_| desk.table.step(&c));
        assert_eq!(read(&c), (0, 0, 0));
        assert_eq!(count(&c.counts.datagrams_out), line.sent.load(Ordering::Relaxed) as u64);
        assert!(count(&c.counts.bytes_out) > 0 && count(&c.counts.ticks) == 10);
        // Then one slower than the match, one whose path is too narrow, one that takes none.
        let wants: [(Sent, (u64, u64, u64)); 3] =
            [(Sent::Crowded, (3, 0, 0)), (Sent::TooLarge, (3, 2, 0)), (Sent::Refused, (3, 2, 4))];
        for (says, want) in wants {
            *line.says.lock().unwrap() = says;
            // (A tick of this room is one datagram: as many ticks as it takes, and no more.)
            for _ in 0..4 {
                if read(&c) != want {
                    desk.table.step(&c);
                }
            }
            assert_eq!(read(&c), want, "{says:?}");
        }
        // However long it goes on, the player is still in their seat: a datagram lost is not a
        // line gone.
        (0..300).for_each(|_| desk.table.step(&c));
        assert_eq!((desk.people(), count(&c.counts.seats_swept)), (1, 0));
    }

    #[test]
    fn each_of_a_rooms_own_counts_goes_to_its_own_count_outside() {
        // Every count a room keeps, each a different number.
        let now = Stats {
            datagrams: 1,
            bytes: 2,
            records: 13,
            records_whole: 14,
            own_whole: 15,
            malformed: 3,
            inputs_late: 4,
            inputs_ahead: 5,
            acts_out_of_window: 6,
            acts_deferred: 7,
            events_dropped: 8,
            event_gaps: 9,
            retold_dropped: 10,
            events_held: 11,
            records_held: 12,
            ticks_held: 16,
            tape_broken: 17,
        };
        let gauge = Gauge::default();
        tell(&now, &Stats::default(), &gauge);
        // Told again with nothing new, nothing is added.
        tell(&now, &now, &gauge);
        for counts in [&gauge.counts, &gauge.all.rooms] {
            let mut got = vec![];
            counts.each(|name, n| got.push((name, n)));
            got.retain(|(_, n)| *n > 0);
            let want = [
                ("malformed", 3),
                ("inputs_late", 4),
                ("inputs_ahead", 5),
                ("acts_out_of_window", 6),
                ("acts_deferred", 7),
                ("events_dropped", 8),
                ("event_gaps", 9),
                ("retold_dropped", 10),
                ("events_held", 11),
                ("records_held", 12),
                ("ticks_held", 16),
                ("tapes_broken", 17),
                ("datagrams_out", 1),
                ("bytes_out", 2),
                ("records_out", 13),
                ("records_whole", 14),
                ("own_whole", 15),
            ];
            assert_eq!(got, want);
        }
    }

    /// Steps `table` `ticks` times, taking what it hands the queue when `written`.
    fn taped(
        table: &mut Table<Toy, Wire>,
        from: &Receiver<crate::tapes::Block>,
        ticks: u32,
        written: bool,
    ) -> Vec<u8> {
        let (gauge, mut tape) = (Gauge::default(), vec![]);
        for _ in 0..ticks {
            table.step(&gauge);
            while written && let Ok(block) = from.try_recv() {
                tape.extend_from_slice(block.bytes());
            }
        }
        tape
    }

    #[test]
    fn a_rooms_tape_goes_to_the_queue_as_it_is_played_and_ends_with_the_room() {
        use netkit_room::tape::{End, Played, replay};
        let (reel, from) = Reel::alone(4, Arc::default());
        let mut table = Table::<Toy, Wire>::new(Room::taped(7, true)).taping(Some(reel));
        let mut tape = taped(&mut table, &from, 3_000, true);
        assert_eq!(table.room.stats().tape_broken, 0);
        // Once a second, so nothing of it is ever long in the room.
        assert!(table.room.tape().len() < 64, "{} bytes wait", table.room.tape().len());
        drop(table);
        let last: Vec<_> = from.try_iter().collect();
        assert!(last.last().is_some_and(|b| b.last) && last.iter().filter(|b| b.last).count() == 1);
        last.iter().for_each(|b| tape.extend_from_slice(b.bytes()));
        assert_eq!(replay::<Toy>(&tape), Ok(Played { ticks: 3_000, checked: 3_000, end: End::Finished }));
    }

    #[test]
    fn a_tape_nobody_writes_is_broken_off_and_counted_and_the_room_goes_on() {
        use netkit_room::tape::{End, Played, replay};
        // A queue of one block, and nobody at its other end for a hundred seconds.
        let (reel, from) = Reel::alone(1, Arc::default());
        let mut table = Table::<Toy, Wire>::new(Room::taped(7, true)).taping(Some(reel));
        let gauge = Gauge::default();
        (0..3_000).for_each(|_| table.step(&gauge));
        assert_eq!((count(&gauge.counts.tapes_broken), count(&gauge.counts.ticks)), (1, 3_000));
        assert_eq!(table.room.tick(), 3_000);
        // Read again, what there was of it comes, says where it was broken off, and is the
        // same match up to there.
        let mut tape = taped(&mut table, &from, 60, true);
        assert!(table.room.tape().is_empty());
        drop(table);
        from.try_iter().for_each(|b| tape.extend_from_slice(b.bytes()));
        match replay::<Toy>(&tape) {
            Ok(Played { ticks, end: End::Broken, .. }) if ticks > 60 && ticks < 3_000 => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_tape_whose_end_goes_nowhere_is_counted_as_its_room_ends() {
        // Nobody writes. The step at which the room's own tape fills, and is told as any is:
        let broke = {
            let (reel, _from) = Reel::alone(1, Arc::default());
            let mut table = Table::<Toy, Wire>::new(Room::taped(7, true)).taping(Some(reel));
            let gauge = Gauge::default();
            (1..).find(|_| (table.step(&gauge), count(&gauge.counts.tapes_broken) == 1).1).unwrap()
        };
        // A room that ends the step before has no room left for its end, which breaks the tape
        // off with no step after it to say so; and the queue is still full a second on.
        let counts = Arc::<Counts>::default();
        let (reel, from) = Reel::alone(1, counts.clone());
        let mut table = Table::<Toy, Wire>::new(Room::taped(7, true)).taping(Some(reel));
        let gauge = Gauge::default();
        (1..broke).for_each(|_| table.step(&gauge));
        assert_eq!((count(&gauge.counts.tapes_broken), count(&counts.server.tapes_failed)), (0, 0));
        drop(table);
        assert_eq!((count(&counts.rooms.tapes_broken), count(&counts.server.tapes_failed)), (1, 1));
        // What did go was not its last.
        assert!(from.try_iter().all(|b| !b.last));
    }

    #[test]
    fn a_tick_is_timed_and_one_that_overran_is_counted_and_shows_for_a_window() {
        let gauge = Gauge::default();
        let (ms, period) = (Duration::from_millis, Duration::from_millis(33));
        // Ticks that took a millisecond of their thirty-three: none overran.
        (0..100).for_each(|_| gauge.ticked(ms(1), period, false));
        assert_eq!((count(&gauge.counts.overran), gauge.worst_us()), (0, 1_000));
        // One takes forty: it overran, and is the worst at once.
        gauge.ticked(ms(40), period, false);
        assert_eq!((count(&gauge.counts.overran), gauge.worst_us()), (1, 40_000));
        // It is still shown when its window ends, and through the next...
        gauge.ticked(ms(1), period, true);
        (0..100).for_each(|_| gauge.ticked(ms(2), period, false));
        assert_eq!(gauge.worst_us(), 40_000);
        // ...and after that the worst is what the worst has been since: it does not mark the
        // room for life, as the longest since it began does.
        gauge.ticked(ms(2), period, true);
        gauge.ticked(ms(1), period, false);
        assert_eq!((gauge.worst_us(), gauge.longest_us.load(Ordering::Relaxed)), (2_000, 40_000));
        assert_eq!(count(&gauge.counts.overran), 1);
    }

    #[test]
    fn a_room_whose_thread_stops_ticking_is_found_stalled_once_and_found_again_when_it_ticks() {
        let all = Arc::<Counts>::default();
        let gauge = Gauge::new(all.clone());
        let after = STALLED.as_micros() as u64;
        let read = || (count(&all.server.rooms_stalled), count(&all.server.rooms_recovered));
        // A room still making its game is not one that has stopped ticking: past the time a
        // stall is called at it is not stalled, however often it is looked at...
        let opened = now_us();
        assert!((0..5).all(|_| !gauge.stalled(opened + after + 100_000, after)) && !gauge.is_stalled());
        // ...nor up to the time a room has to start in.
        let starting = STARTING.as_micros() as u64;
        assert!(!gauge.stalled(opened + starting - 1_000, after));
        assert_eq!(read(), (0, 0), "a room being made was counted stalled");
        // Its game is made: from then, it has a tick's allowance.
        gauge.made();
        let t0 = now_us();
        // Just under the time: not stalled, however often it is looked at.
        assert!(!gauge.stalled(t0 + after - 1_000, after) && !gauge.is_stalled());
        assert_eq!(read(), (0, 0));
        // Past it: stalled, and counted once however many look.
        assert!((0..5).all(|_| gauge.stalled(t0 + after + 100_000, after)));
        assert!(gauge.is_stalled());
        assert_eq!(read(), (1, 0));
        // Its thread finishes a tick after all: it is a room again.
        gauge.ticked(Duration::from_secs(4), Duration::from_millis(33), false);
        assert!(!gauge.is_stalled() && !gauge.stalled(now_us(), after));
        assert_eq!(read(), (1, 1));
        // A room that is over is not a room stalled.
        gauge.over.store(true, Ordering::Release);
        assert!(!gauge.stalled(now_us() + 10 * after, after));
        assert_eq!(read(), (1, 1));
    }

    #[test]
    fn a_room_that_never_makes_its_game_is_found_stalled_in_the_end() {
        let all = Arc::<Counts>::default();
        let gauge = Gauge::new(all.clone());
        let (t0, starting) = (now_us(), STARTING.as_micros() as u64);
        assert!(gauge.stalled(t0 + starting + 100_000, STALLED.as_micros() as u64) && gauge.is_stalled());
        assert_eq!(count(&all.server.rooms_stalled), 1);
        // Made after all, it is a room again at its first tick.
        gauge.made();
        gauge.ticked(Duration::from_millis(1), Duration::from_millis(33), false);
        assert!(!gauge.is_stalled());
        assert_eq!(count(&all.server.rooms_recovered), 1);
    }

    #[test]
    fn a_room_ends_when_it_has_been_empty_or_its_server_has_gone_and_is_counted_by_which() {
        let Desk { room, mail, table, .. } = Desk::new();
        let all = room.gauge.all.clone();
        // Nobody in it for as long as an empty room is kept (a moment, here).
        run(table, &mail, &room.gauge, Duration::from_millis(40));
        let read = || (count(&all.server.rooms_closed_empty), count(&all.server.rooms_closed_server_gone));
        assert_eq!(read(), (1, 0));
        assert!(count(&room.gauge.counts.ticks) > 0);
        // Its server gone: it ends at its next look, long before it would for being empty.
        let Desk { room, mail, table, .. } = Desk::new();
        let gauge = Arc::new(Gauge::new(all.clone()));
        drop(room);
        run(table, &mail, &gauge, EMPTY);
        assert_eq!(read(), (1, 1));
    }

    #[test]
    fn rooms_opened_are_counted_and_one_whose_game_panics_is_counted_failed() {
        let rooms = Rooms::<Toy>::new(4, false, Limits::default());
        let kept = [rooms.find("a", ip(1)).unwrap(), rooms.find("b", ip(2)).unwrap()];
        assert_eq!(count(&rooms.counts.server.rooms_opened), 2);
        assert_eq!(rooms.watch(), 0, "a room that ticks is not stalled");
        // The server goes: both end, counted as that and not as failures.
        let all = rooms.counts.clone();
        drop((kept, rooms));
        for _ in 0..200 {
            if count(&all.server.rooms_closed_server_gone) == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!((count(&all.server.rooms_closed_server_gone), count(&all.server.rooms_failed)), (2, 0));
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
        assert_eq!(Line::send(&ours, b"a snapshot"), Sent::Went);
        assert_eq!(&*theirs.receive_datagram().await.unwrap(), b"a snapshot");
        // What can't go is lost, and the line is no less there for it: a datagram too big for
        // the path, and far more of them at once than may wait to go out.
        assert_eq!(Line::send(&ours, &[0; 60_000]), Sent::TooLarge, "too big a datagram is said to be");
        let mut crowded = 0;
        for _ in 0..2_000 {
            let sent = Line::send(&ours, &[0; 1_000]);
            assert!(matches!(sent, Sent::Went | Sent::Crowded), "a full buffer was taken for {sent:?}");
            crowded += usize::from(sent == Sent::Crowded);
        }
        // Two megabytes at once into the few ticks that may wait: most pushed an older one out,
        // and each that did said so.
        assert!(crowded > 1_000, "{crowded} of 2,000 said they crowded another out");
        // The player goes, with no word to any room: from then on it says so.
        theirs.close(0u32.into(), b"gone");
        ours.closed().await;
        assert_eq!(Line::send(&ours, b"a snapshot"), Sent::Gone, "a line that has gone says it is there");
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
    type Asking = std::pin::Pin<Box<dyn Future<Output = Option<(Handle<Wire>, Sat)>>>>;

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
    fn a_narrow_line_is_asked_what_it_takes_when_a_seat_is_taken_back_on_it() {
        const TAKES: usize = 46;
        let narrow = || Wire { takes: Some(TAKES), ..Wire::default() };
        let mut desk = Desk::keeping(Duration::from_secs(20));
        let first = narrow();
        let who = desk.sit(&first).unwrap();
        let others: Vec<Wire> = (1..Toy::SEATS).map(|_| Wire::default()).collect();
        others.iter().for_each(|line| assert!(desk.sit(line).is_some()));
        let mut at = 0.0;
        let mut play = |desk: &mut Desk, ticks: u32| {
            for _ in 0..ticks {
                at += 1.0 / f64::from(Toy::TICK_HZ);
                desk.step_at(at);
            }
        };
        play(&mut desk, 60);
        let largest = |line: &Wire| line.largest.load(Ordering::Relaxed);
        let seated_narrow = |desk: &Desk| count(&desk.room.gauge.counts.seated_narrow);
        assert!(largest(&others[0]) > TAKES, "a match with a datagram over {TAKES} bytes is what this needs");
        assert!((1..=TAKES).contains(&largest(&first)), "{}", largest(&first));
        assert_eq!(seated_narrow(&desk), 1);
        // Their line goes, and they are back on another as narrow: everything is told again
        // from the start, in datagrams that one takes.
        first.cut.store(true, Ordering::Relaxed);
        play(&mut desk, 2);
        let second = narrow();
        assert!(desk.back(&second, who.seat, desk.tokens[&who.seat]).is_some());
        play(&mut desk, 60);
        assert!((1..=TAKES).contains(&largest(&second)), "{}", largest(&second));
        assert_eq!(seated_narrow(&desk), 2);
        // And back once more on a line that says nothing of what it takes: the kit's own size.
        second.cut.store(true, Ordering::Relaxed);
        play(&mut desk, 2);
        let third = Wire::default();
        assert!(desk.back(&third, who.seat, desk.tokens[&who.seat]).is_some());
        play(&mut desk, 60);
        assert!(largest(&third) > TAKES, "{}", largest(&third));
        assert_eq!(seated_narrow(&desk), 2);
    }

    #[test]
    fn whoever_waits_for_their_seat_gets_it() {
        let mut desk = Desk::new();
        let mut asking = ask(&desk);
        desk.hear();
        let waker = std::task::Waker::noop();
        let std::task::Poll::Ready(Some((room, (who, _)))) =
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
        let Desk { room, mail, mut table, .. } = Desk::new();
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
        // (Its share is two a half minute: one more in fifteen seconds, and it is told so.)
        assert_eq!(find("three", Duration::ZERO).err(), Some(Full::Pace(15)));
        assert_eq!(find("three", Duration::from_secs(10)).err(), Some(Full::Pace(5)));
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
    fn a_rooms_salt_is_drawn_apart_said_only_as_its_commitment_and_told_once_the_room_is_over() {
        // (SHA-256 of sixteen zeros, as `sha256sum` has it.)
        assert_eq!(
            commitment(&Salt::default()),
            "374708fff7719dd5979ec875d56cd2286f6d3cf7ec317a3b25632aab28ec37bb"
        );
        // A seed, four letters of a name, and the salt: the sixteen bytes after them.
        let bytes: Vec<u8> = (0..40).map(|k| k * 5 + 1).collect();
        SCRIPT.set((bytes.clone(), 0));
        let mut rooms = Rooms::<Toy>::drawing(4, false, Limits::default(), scripted);
        rooms.empty = Duration::from_millis(40);
        let kept = rooms.find("", IpAddr::from([127, 0, 0, 1])).unwrap();
        let salt = Salt::new(bytes[12..28].try_into().unwrap());
        let room = kept.room.clone();
        assert_eq!(&*room.commit, commitment(&salt));
        // While it is open nothing is told, and what is said of it is not the salt.
        assert!(rooms.revealed().is_empty() && rooms.list().len() == 1);
        let hex = crate::hex(&salt.bytes());
        assert!(!room.commit.contains(&hex[..8]) && !format!("{salt:?}").contains(&hex[..4]));
        // Nobody comes, and it closes: then it is told, with what was said of it.
        drop(kept);
        let end = Instant::now() + Duration::from_secs(5);
        while !room.gauge.over.load(Ordering::Acquire) && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        while rooms.revealed().is_empty() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rooms.revealed(), [(room.commit.to_string(), hex)]);
        assert!(rooms.list().is_empty());
    }

    #[test]
    fn the_salts_told_are_the_last_there_is_room_for() {
        let told = Told::default();
        let salt = |n: usize| Salt::new([n as u8; 16]);
        for n in 0..REVEALED + 3 {
            reveal(&told, commitment(&salt(n)).into(), &salt(n));
        }
        let told = told.lock().unwrap();
        assert_eq!(told.len(), REVEALED);
        assert_eq!(&*told[0].0, commitment(&salt(3)));
        assert_eq!(told[REVEALED - 1].1, crate::hex(&salt(REVEALED + 2).bytes()));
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
        assert_eq!(count(&rooms.counts.server.no_randomness), 2, "each time, it is counted");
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

    /// What a line hands QUIC arrives as what the transport library hands it does: the same
    /// session's and the same bytes, over a real connection, for more than its blocks hold so
    /// that each is used again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_datagram_handed_to_quic_arrives_as_the_transport_librarys_own() {
        use wtransport::tls::Sha256Digest;
        use wtransport::{ClientConfig, Endpoint, ServerConfig};
        crate::install_crypto();
        let (identity, hash) = crate::endpoint::self_signed_identity().unwrap();
        let config = ServerConfig::builder()
            .with_bind_address("127.0.0.1:0".parse().unwrap())
            .with_custom_transport(identity, crate::endpoint::transport())
            .build();
        let server = Endpoint::server(config).unwrap();
        let port = server.local_addr().unwrap().port();
        let theirs = tokio::spawn(async move {
            let config = ClientConfig::builder()
                .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
                .with_server_certificate_hashes([Sha256Digest::new(hash)])
                .build();
            Endpoint::client(config).unwrap().connect(format!("https://127.0.0.1:{port}/")).await.unwrap()
        });
        let ours = server.accept().await.await.unwrap().accept().await.unwrap();
        let theirs = theirs.await.unwrap();
        assert_eq!(ours.session_id().into_u64(), 0, "a connection's first session");
        let mut sent = 0;
        for k in 0..400usize {
            let datagram: Vec<u8> = (0..k * 37 % 1_150).map(|b| (b * 31 + k) as u8).collect();
            ours.send_datagram(&datagram).unwrap();
            assert_eq!(Line::send(&ours, &datagram), Sent::Went);
            // The transport library reads whose each is off its front, and hands on the rest.
            let library = theirs.receive_datagram().await.unwrap();
            let line = theirs.receive_datagram().await.unwrap();
            assert_eq!(line.session_id(), library.session_id());
            assert_eq!((&*line, &*library), (&datagram[..], &datagram[..]), "datagram {k}");
            sent += 1 + line.len();
        }
        assert!(sent > 3 * BLOCK, "{sent} bytes: each block is to be used again");
        // And a line that has gone is one that has gone.
        theirs.close(0u32.into(), b"");
        ours.closed().await;
        assert_eq!(Line::send(&ours, b"late"), Sent::Gone);
    }
}
