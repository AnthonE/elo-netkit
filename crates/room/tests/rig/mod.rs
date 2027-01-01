//! A room and real clients joined by lines as bad as lines get, in virtual time: no sockets and no
//! clock, so a minute of it runs in a moment and a seed plays the same run every time.
//!
//! A [`Link`] is one way along a line: it delays, jitters, loses, shuffles, doubles, fades (a
//! burst of loss), goes down altogether for a while, or holds everything and lets it land at once.
//! It may carry only so many bytes a second, what is over waiting in a buffer that drops what it
//! has no room for.
//! A [`Page`] is a player's: it makes frames at its own rate, and may be hidden (frames stop,
//! datagrams are still taken as they come, and acked) or frozen (nothing runs, and what queued is read at
//! once when it is back, stamped then). All of it can be set while a match runs.
//!
//! The server steps at its tick; what pages sent goes in as it landed, stamped when it landed.
//! What the rig alone can know is kept for a test to read: how early each tick's input was in the
//! server's hands ([`Page::early`]), what each link carried, and the server's time to the fraction
//! ([`Rig::server_now`]).

#![allow(dead_code)]

use std::collections::VecDeque;

use netkit_client::Client;
use netkit_room::Room;
use netkit_sim::wire::input::InputPacket;
use netkit_sim::{Game, Pcg32};

/// What one way along a line does to a datagram.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// How long it takes (ms), and how much more or less any one may.
    pub ms: f32,
    pub jitter: f32,
    /// The share lost, each on its own.
    pub loss: f32,
    /// The share held back `shuffle_ms` more, to land behind those sent after it.
    pub shuffle: f32,
    pub shuffle_ms: f32,
    /// The share that lands twice.
    pub twice: f32,
    /// The chance a datagram begins a fade: `fade_ms` in which every one is lost.
    pub fade: f32,
    pub fade_ms: f32,
}

impl Shape {
    /// A line that only delays.
    pub const fn clean(ms: f32) -> Self {
        Shape {
            ms,
            jitter: 0.0,
            loss: 0.0,
            shuffle: 0.0,
            shuffle_ms: 0.0,
            twice: 0.0,
            fade: 0.0,
            fade_ms: 0.0,
        }
    }

    /// One that delays, jitters and loses: what the kit's tests have always played over.
    pub const fn lossy(ms: f32, jitter: f32, loss: f32) -> Self {
        Shape { jitter, loss, ..Self::clean(ms) }
    }
}

/// What a line's own headers add to a datagram (bytes): IP's, UDP's and QUIC's, about.
pub const WRAP: usize = 48;

/// One way along a line.
pub struct Link {
    pub shape: Shape,
    r: Pcg32,
    going: VecDeque<(f64, Vec<u8>)>,
    /// Until when everything is lost: a fade of the line's own, and an outage a test asked for.
    faded: f64,
    cut: f64,
    /// Until when nothing lands.
    stalled: f64,
    /// The bytes a second it carries (0: all it is given), and the bytes that may wait for it.
    rate: f64,
    room: f64,
    /// When it will have carried all that waits.
    clear: f64,
    /// Datagrams lost for want of room to wait in: they are among `lost` too.
    pub full: u64,
    /// Datagrams given to it, those it lost, and the bytes given.
    pub offered: u64,
    pub lost: u64,
    pub bytes: u64,
    /// The biggest datagram given.
    pub biggest: usize,
    /// Every byte given, in order, as one number (FNV-1a, each datagram after its length).
    pub said: u64,
}

impl Link {
    pub fn new(shape: Shape, seed: u64, stream: u64) -> Self {
        Link {
            shape,
            r: Pcg32::new(seed, stream),
            going: VecDeque::new(),
            faded: 0.0,
            cut: 0.0,
            stalled: 0.0,
            rate: 0.0,
            room: 0.0,
            clear: 0.0,
            full: 0,
            offered: 0,
            lost: 0,
            bytes: 0,
            biggest: 0,
            said: 0xcbf2_9ce4_8422_2325,
        }
    }

    /// Everything sent from `now` for `secs` is lost. (`f64::INFINITY`: until it is [`mend`]ed.)
    ///
    /// [`mend`]: Self::mend
    pub fn cut(&mut self, now: f64, secs: f64) {
        self.cut = now + secs;
    }

    pub fn mend(&mut self) {
        self.cut = 0.0;
    }

    /// Nothing lands for `secs` from `now`: what is on its way and what is sent meanwhile waits,
    /// and lands together when it is over, in the order it was sent.
    pub fn stall(&mut self, now: f64, secs: f64) {
        self.stalled = now + secs;
        for g in &mut self.going {
            g.0 = g.0.max(self.stalled);
        }
    }

    /// From here on it carries `rate` bytes a second, and `room` bytes may wait for it: one
    /// that finds no room is lost, as at the end of a router's queue. Every datagram weighs
    /// [`WRAP`] more than it holds. (A rate of 0: it carries all it is given again.)
    pub fn slow(&mut self, rate: f64, room: usize) {
        (self.rate, self.room) = (rate, room as f64);
    }

    /// How long one sent at `now` would wait its turn (s).
    pub fn waits(&self, now: f64) -> f64 {
        (self.clear - now).max(0.0)
    }

    pub fn send(&mut self, now: f64, b: &[u8]) {
        let s = self.shape;
        self.offered += 1;
        self.bytes += b.len() as u64;
        self.biggest = self.biggest.max(b.len());
        for byte in (b.len() as u16).to_le_bytes().iter().chain(b) {
            self.said = (self.said ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
        if s.fade > 0.0 && now >= self.faded && self.r.unit() < s.fade {
            self.faded = now + f64::from(s.fade_ms) / 1000.0;
        }
        if now < self.cut || now < self.faded || (s.loss > 0.0 && self.r.unit() < s.loss) {
            self.lost += 1;
            return;
        }
        // Its turn on a slow line comes when all that waits has gone, and it takes its own time.
        let mut waited = 0.0;
        if self.rate > 0.0 {
            let weight = (b.len() + WRAP) as f64;
            if self.waits(now) * self.rate + weight > self.room {
                self.lost += 1;
                self.full += 1;
                return;
            }
            self.clear = self.clear.max(now) + weight / self.rate;
            waited = self.clear - now;
        }
        let copies = if s.twice > 0.0 && self.r.unit() < s.twice { 2 } else { 1 };
        for _ in 0..copies {
            let mut ms = s.ms;
            if s.jitter > 0.0 {
                ms += self.r.between(-s.jitter, s.jitter);
            }
            if s.shuffle > 0.0 && self.r.unit() < s.shuffle {
                ms += s.shuffle_ms;
            }
            let at = (now + waited + f64::from(ms.max(0.0)) / 1000.0).max(self.stalled);
            self.going.push_back((at, b.to_vec()));
        }
    }

    /// The earliest that has landed by `now`, and when it did. Of two that landed together, the
    /// one sent first.
    pub fn take(&mut self, now: f64) -> Option<(f64, Vec<u8>)> {
        let (k, _) = self.going.iter().enumerate().min_by(|a, b| a.1.0.total_cmp(&b.1.0))?;
        if self.going[k].0 <= now { self.going.remove(k) } else { None }
    }

    /// Datagrams on their way.
    pub fn going(&self) -> usize {
        self.going.len()
    }
}

/// Whatever was done to its line, a page is handed only what the room sent it: one it refuses
/// fails the test it is in, as a packet of a page's that the room refuses does.
const READS: &str = "a page reads every datagram the room sent it";

/// How a page is not running.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asleep {
    /// A tab out of view: no frames, so no input is sent; datagrams are taken as they come, and
    /// acked.
    Hidden,
    /// Nothing runs at all: what came meanwhile is read at once afterwards, and stamped then.
    Frozen,
}

/// One player's page, and its line.
pub struct Page<G: Game> {
    pub seat: usize,
    pub client: Client<G>,
    pub down: Link,
    pub up: Link,
    /// Seconds between its frames.
    pub every: f64,
    next: f64,
    asleep: Option<(f64, Asleep)>,
    /// When each tick's input first reached the server, by tick.
    landed: Vec<f64>,
    /// For every tick stepped since this page's first input landed: how long before the step its
    /// input was there (ms), or `None` where the server had to stand in for it.
    pub early: Vec<Option<f32>>,
    /// It stamps a datagram when it reads it, at its frame, as a page over a real line does: it
    /// cannot know when one landed. Without this a datagram is stamped as it landed.
    pub stamp_read: bool,
    /// Frames made.
    pub frames: u64,
}

impl<G: Game> Page<G> {
    /// The page is out of view for `secs` from `now` ([`f64::INFINITY`]: until [`wake`](Self::wake)).
    pub fn hide(&mut self, now: f64, secs: f64) {
        self.asleep = Some((now + secs, Asleep::Hidden));
    }

    /// The page does not run for `secs` from `now`.
    pub fn freeze(&mut self, now: f64, secs: f64) {
        self.asleep = Some((now + secs, Asleep::Frozen));
    }

    /// Its frames come `secs` later from here on: where in a tick they fall.
    pub fn shift(&mut self, secs: f64) {
        self.next += secs;
    }

    /// Back at its next frame.
    pub fn wake(&mut self) {
        if let Some(a) = &mut self.asleep {
            a.0 = 0.0;
        }
    }

    pub fn awake(&self) -> bool {
        self.asleep.is_none()
    }

    /// Both ways along its line at once.
    pub fn line(&mut self, shape: Shape) {
        (self.down.shape, self.up.shape) = (shape, shape);
    }

    /// Ticks the server stood in for this page.
    pub fn stood_in(&self) -> usize {
        self.early.iter().filter(|e| e.is_none()).count()
    }
}

/// What a [`Rig::step`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Did {
    /// The server stepped and sent.
    Tick,
    /// This page made a frame (or would have, were it awake).
    Frame(usize),
}

pub struct Rig<G: Game> {
    pub room: Room<G>,
    pub pages: Vec<Page<G>>,
    /// The time, in seconds: every page's clock and the server's.
    pub now: f64,
    /// What a page holds at a frame: its seat, and the newest tick it has input for.
    pub held: Box<dyn FnMut(usize, u32) -> G::Input>,
    seed: u64,
    next_tick: f64,
    stepped: f64,
    out: Vec<(usize, Vec<u8>)>,
}

impl<G: Game> Rig<G> {
    /// `room` with nobody of the rig's in it yet, everything random from `seed`.
    pub fn new(room: Room<G>, seed: u64) -> Self {
        Rig {
            room,
            pages: vec![],
            now: 0.0,
            held: Box::new(|_, _| G::Input::default()),
            seed,
            next_tick: 0.0,
            stepped: 0.0,
            out: vec![],
        }
    }

    /// Seats a player on a line that is `shape` both ways, their page at 60 frames a second.
    /// Each link has dice of its own, so what one line does never changes another's luck.
    pub fn join(&mut self, shape: Shape) -> usize {
        let k = self.pages.len();
        let seat = self.room.join().expect("a free seat");
        self.pages.push(Page {
            seat,
            client: Client::new(),
            down: Link::new(shape, self.seed, 2 * k as u64 + 1),
            up: Link::new(shape, self.seed, 2 * k as u64 + 2),
            every: 1.0 / 60.0,
            next: self.now + 1.0 / 60.0,
            asleep: None,
            landed: vec![],
            early: vec![],
            stamp_read: false,
            frames: 0,
        });
        k
    }

    /// The server's time in ticks, to the fraction: a tick's number as it is stepped. (It stands
    /// still while a tick is [`late`](Self::late).)
    pub fn server_now(&self) -> f64 {
        f64::from(self.room.tick()) + ((self.now - self.stepped) * f64::from(G::TICK_HZ)).min(1.0)
    }

    /// The server's next tick comes `secs` late, and it carries on from there without making up
    /// the ticks between: a room that overran and took its time from the clock again. To every
    /// page the server's time has gone back.
    pub fn late(&mut self, secs: f64) {
        self.next_tick += secs;
    }

    /// The next thing due: a page's frame, or the server's tick. (A frame due as a tick is goes
    /// first: what it sends is on its way, not there.)
    pub fn step(&mut self) -> Did {
        let frame =
            self.pages.iter().enumerate().map(|(k, p)| (p.next, k)).min_by(|a, b| a.0.total_cmp(&b.0));
        match frame {
            Some((at, k)) if at <= self.next_tick + 1e-9 => {
                self.now = self.now.max(at);
                self.frame(k);
                Did::Frame(k)
            }
            _ => {
                self.now = self.now.max(self.next_tick);
                self.tick_server();
                Did::Tick
            }
        }
    }

    /// One server tick and every frame before the next.
    pub fn tick(&mut self) {
        self.tick_with(|_, _| {});
    }

    /// The same, with `each` called after every frame a page made: the rig, and which page.
    pub fn tick_with(&mut self, mut each: impl FnMut(&mut Self, usize)) {
        let mut ticked = false;
        loop {
            let frame_next = self.pages.iter().any(|p| p.next <= self.next_tick + 1e-9);
            if ticked && !frame_next {
                return;
            }
            match self.step() {
                Did::Tick => ticked = true,
                Did::Frame(k) => each(self, k),
            }
        }
    }

    pub fn ticks(&mut self, n: u32) {
        (0..n).for_each(|_| self.tick());
    }

    fn tick_server(&mut self) {
        let us = |s: f64| (s * 1e6) as u64;
        let next = self.room.tick() + 1;
        for p in &mut self.pages {
            while let Some((at, b)) = p.up.take(self.now) {
                // Which ticks this brought, as the room will take them: for the page's account.
                if let Ok(i) = InputPacket::<G::Input, G::Act>::decode(&b) {
                    for t in (0..i.n_inputs as u32).filter_map(|back| i.tick.checked_sub(back)) {
                        if t >= next && t - next < 62 {
                            let t = t as usize;
                            if p.landed.len() <= t {
                                p.landed.resize(t + 1, f64::INFINITY);
                            }
                            p.landed[t] = p.landed[t].min(at);
                        }
                    }
                }
                self.room.receive(p.seat, &b, us(at)).expect("a page's packet is one the room reads");
            }
        }
        self.room.step();
        self.stepped = self.now;
        self.next_tick = self.now + 1.0 / f64::from(G::TICK_HZ);
        for p in &mut self.pages {
            let at = p.landed.get(next as usize).copied().filter(|at| at.is_finite());
            if at.is_some() || !p.early.is_empty() {
                p.early.push(at.map(|at| ((self.now - at) * 1000.0) as f32));
            }
        }
        let mut out = std::mem::take(&mut self.out);
        self.room.send(us(self.now), &mut |s, b| out.push((s, b.to_vec())));
        for (s, b) in out.drain(..) {
            if let Some(p) = self.pages.iter_mut().find(|p| p.seat == s) {
                p.down.send(self.now, &b);
            }
        }
        self.out = out;
    }

    fn frame(&mut self, k: usize) {
        let (now, p) = (self.now, &mut self.pages[k]);
        p.next = now + p.every;
        p.frames += 1;
        let mut read_late = false;
        match p.asleep {
            Some((until, how)) if now < until - 1e-9 => {
                if how == Asleep::Hidden {
                    // It runs when a datagram comes, and says then what it has.
                    while let Some((at, b)) = p.down.take(now) {
                        p.client.receive(&b, at).expect(READS);
                        let mut buf = [0; 1200];
                        if let Some(n) = p.client.ack(at, &mut buf) {
                            p.up.send(at, &buf[..n]);
                        }
                    }
                }
                return;
            }
            Some((_, how)) => (p.asleep, read_late) = (None, how == Asleep::Frozen),
            None => {}
        }
        while let Some((at, b)) = p.down.take(now) {
            p.client.receive(&b, if read_late || p.stamp_read { now } else { at }).expect(READS);
        }
        let held = (self.held)(p.seat, p.client.ticks().1);
        if p.client.update(now, held) {
            let mut buf = [0; 1200];
            let n = p.client.packet(now, &mut buf).expect("a page with input to send writes its packet");
            p.up.send(now, &buf[..n]);
        }
    }
}
