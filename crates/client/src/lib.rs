//! The player's half: what the server said, what the player is doing about it before the server
//! answers, and what to draw this instant.
//!
//! Hand it datagrams as they come ([`Client::receive`]), what the player holds each frame
//! ([`Client::update`]), and send what [`Client::packet`] gives you. Then draw [`Client::me`] and
//! [`Client::things`]. It has no socket, no engine and no clock: `now` is any clock in seconds that
//! only goes forward.

#![forbid(unsafe_code)]

mod clock;

pub use clock::{Clock, Said};

use std::collections::VecDeque;

use netkit_sim::wire::ack::{AckWindow, Verdict};
use netkit_sim::wire::input::{InputPacket, MAX_ACTS, MAX_TICKS, Stamped};
use netkit_sim::wire::snapshot::{
    EVENT_BACK_BITS, EVENT_COUNT_BITS, EVENT_GAP_BITS, EVENT_WINDOW, Header, KEPT, ME_BACK_BITS, ME_KEPT,
    Place, SLOT_BITS, id_bits,
};
use netkit_sim::wire::{BitReader, Blend, DecodeError, MAX_DATAGRAM, MAX_FIELDS, Words, record};
use netkit_sim::{Game, Record, floats};

/// Ticks of the player's input and predictions kept.
const HISTORY: usize = 512;
/// Records of an entity kept to draw between: more than the view is ever behind the newest.
const TRACK: usize = 32;
/// How long an entity that lay still takes to be drawn into its next record (s), a tick at least.
const BLEND: f64 = 0.1;
/// How long the player is predicted on from the server's last word on them (s), and no further
/// than is kept. Past it they are drawn where that word and their input since had them by then,
/// and [`Health::stale`] says so: the server may have them anywhere. Longer than an outage a
/// line comes back from, so that one is walked through as the line's player would have it.
const PREDICT: f64 = 3.0;
/// How long after a frame a page's frames are taken to have stopped (s): longer than any page's
/// stride, and far less than the server keeps anything waiting for an ack.
const QUIET: f64 = 0.25;
/// A frame that comes this long and a tick after the last (s) is late for any page that keeps up.
const STUMBLE: f64 = 0.05;
/// Events kept for a page whose frames have stopped while it goes on answering for them: as many
/// as the server keeps waiting for a player. With that many unheard it answers no more.
const UNHEARD: usize = EVENT_WINDOW;
/// Acts unconfirmed at once.
const ACTS: usize = 32;
/// How fast a wrong prediction is eased away (1/s).
const SETTLE: f64 = 12.0;
/// The most a correction may leave to ease away, in seconds of the player's own fastest going:
/// past it they were not mispredicted but put somewhere, and are drawn there at once. (A game's
/// [`Game::me_jumped`] says so sooner, knowing its own distances.)
const CATCH_UP: f32 = 1.0;

/// One entity, as the page has it.
#[derive(Clone)]
struct Thing<E: Record> {
    /// The records taken that a change may be against, each where its number put it
    /// ([`Place`]), and a bit for each slot that has one.
    kept: [Words; KEPT as usize],
    has: u8,
    /// What there was to draw and since when, oldest first (`None`: not there).
    track: [(u32, Option<E>); TRACK],
    n: usize,
}

impl<E: Record> Thing<E> {
    fn new() -> Self {
        Self { kept: [[0; MAX_FIELDS]; KEPT as usize], has: 0, track: [(0, None); TRACK], n: 0 }
    }

    fn base(&self, slot: usize) -> Option<&Words> {
        (self.has & (1 << slot) != 0).then(|| &self.kept[slot])
    }

    fn take(&mut self, tick: u32, place: Place, words: Option<&Words>) {
        // As the server keeps it: in every slot its number puts it in, in place of what was
        // there. One that says the entity is gone leaves nothing there to go against.
        for slot in place.slots() {
            match words {
                Some(w) => (self.kept[slot], self.has) = (*w, self.has | 1 << slot),
                None => self.has &= !(1 << slot),
            }
        }
        let new = (tick, words.map(|w| E::from_words(w)));
        if self.n > 0 && self.track[self.n - 1].0 >= tick {
            self.track[self.n - 1] = new;
            return;
        }
        if self.n == TRACK {
            self.track.copy_within(1.., 0);
            self.n -= 1;
        }
        self.track[self.n] = new;
        self.n += 1;
    }

    fn at(&self, at: f64, blend: f64, jumped: fn(&E, &E) -> bool) -> Option<E> {
        let track = &self.track[..self.n];
        let k = track.iter().rposition(|(t, _)| f64::from(*t) <= at)?;
        let (ta, a) = track[k];
        let a = a?;
        let Some(&(tb, Some(b))) = track.get(k + 1) else { return Some(a) };
        if jumped(&a, &b) {
            return Some(a);
        }
        // Nothing said since `a` means nothing changed since: it only set off for `b` at the end.
        let gap = f64::from(tb - ta);
        let over = gap.min(blend);
        let t = (at - f64::from(ta) - (gap - over)) / over;
        Some(if t <= 0.0 { a } else { a.between(&b, t as f32) })
    }
}

/// What the server said happened, in the order it happened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Heard<E> {
    Event(E),
    /// This many events were never sent, here where they would have been: the player was owed
    /// more than the server keeps for one (their page answered nothing for a long while, or the
    /// game told a great many at once). What they carried that is still so, the game tells again
    /// after this, if it has a [`Game::retell`].
    Missed(u32),
}

/// An event as it crossed: its number, its tick, and its words or the size of a gap.
type Crossed = (u16, u32, Result<Words, u32>);

/// What a snapshot said, read whole before any of it is believed.
struct Scratch {
    things: Vec<(u16, Place, Option<Words>)>,
    events: Vec<Crossed>,
}

/// How the connection is doing, for a corner of the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Health {
    pub rtt_ms: f32,
    /// Ticks this player runs ahead of the server, and draws others behind it.
    pub lead: f32,
    pub behind: f32,
    /// Of the last 30 ticks, how many the server had to stand in for.
    pub missed: u8,
    /// How far off the last correction was, summed over the player's drawn fields.
    pub correction: f32,
    /// Events the server never sent this player, all told, and the times it said so
    /// ([`Heard::Missed`]). Both stay at 0 on any line whose page keeps answering.
    pub events_missed: u32,
    pub event_gaps: u32,
    /// How long since the server last said where the player is, as of their last frame (ms).
    pub silent_ms: f32,
    /// That word is too old to go on predicting from: the player is drawn no further on until
    /// there is a newer one. Nobody is removed for it; a page may say the line is bad.
    pub stale: bool,
    /// Datagrams passed over because a newer one had been taken: overtaken on the line, or
    /// doubled. Each is sent again by the server if nothing newer said the same.
    pub late: u32,
    /// Datagrams refused whole because a change in them was against a record not kept here:
    /// 0 on any line, or the two sides keep records by different rules.
    pub no_baseline: u32,
    /// Datagrams refused because they were cut short or not a server's.
    pub refused: u32,
}

pub struct Client<G: Game> {
    clock: Clock,
    ack: AckWindow,
    inputs: [(u32, G::Input); HISTORY],
    /// The newest tick this player has input for.
    newest: u32,
    /// The page's time at their last frame.
    seen: f64,
    acts: VecDeque<Stamped<G::Act>>,
    act_seq: u16,
    /// The next new stream is the same seat on a new line ([`resume`](Self::resume)).
    resuming: bool,

    me_kept: [(u32, Words); ME_KEPT as usize],
    /// The server's last word on the player, and the tick it was for.
    told: Option<(u32, G::Me)>,
    predicted: [(u32, G::Me); HISTORY],
    /// How far what is drawn is from what is predicted, easing away since a moment.
    error: ([f32; MAX_FIELDS], f64),
    /// The most each field of the player has moved in one predicted tick.
    pace: [f32; MAX_FIELDS],

    things: Vec<Thing<G::Entity>>,
    /// What happened, in order, with its tick: waiting for what is drawn to get to it.
    events: VecDeque<(u32, Heard<G::Event>)>,
    /// Events that came before one numbered lower had, by number: kept until it has.
    early: Vec<Option<(u32, Heard<G::Event>)>>,
    event_next: u16,
    events_missed: u32,
    event_gaps: u32,
    scratch: Scratch,
    missed: u8,
    correction: f32,
    /// Datagrams not taken, by why: [`Health::late`], [`Health::no_baseline`], [`Health::refused`].
    passed: [u32; 3],
    /// Something was taken since the server was last told what this page has; and when an ack
    /// alone last went ([`ack`](Self::ack)).
    unsaid: bool,
    acked: f64,
}

impl<G: Game> Default for Client<G> {
    fn default() -> Self {
        Self::new()
    }
}

/// The ticks of input a packet keeps while acts are left out of it to make room: an act left
/// out waits for the next packet and is done all the same, and a tick of input said in one
/// packet only is the server's guess when that packet is lost.
const SAID_AGAIN: usize = 2;

/// `p` into `buf`, in no more than a datagram carries ([`MAX_DATAGRAM`]: the server takes none
/// larger, and a browser sends none past its line's own limit, without a word to the page
/// either way). When the ticks of input said again and the acts still waiting come to more,
/// there are fewer of them in it: the newest acts go first, which wait for the next as they
/// would behind eight, while [`SAID_AGAIN`] ticks of input don't fit beside them, and then as
/// many older ticks as there is room left for. `None` only if one tick's input and one act are
/// too much for `buf`. (A packet that fits, which is most games' every one, is written once.)
fn fitted<I: Record, A: Record>(mut p: InputPacket<I, A>, buf: &mut [u8]) -> Option<usize> {
    let most = buf.len().min(MAX_DATAGRAM);
    if let Some(n) = p.encode(&mut buf[..most]) {
        return Some(n);
    }
    let all = p.n_inputs;
    p.n_inputs = all.min(SAID_AGAIN);
    while p.encode(&mut buf[..most]).is_none() {
        if p.n_acts > 1 {
            p.n_acts -= 1;
        } else if p.n_inputs > 1 {
            p.n_inputs -= 1;
        } else {
            return None;
        }
    }
    // (It ends: with the ticks it has now, it fits.)
    let fits = p.n_inputs;
    p.n_inputs = all;
    loop {
        if let Some(n) = p.encode(&mut buf[..most]) {
            return Some(n);
        }
        p.n_inputs = (p.n_inputs - 1).max(fits);
    }
}

impl<G: Game> Client<G> {
    pub fn new() -> Self {
        Self {
            clock: Clock::new(G::TICK_HZ),
            ack: AckWindow::default(),
            inputs: [(0, G::Input::default()); HISTORY],
            newest: 0,
            seen: f64::NEG_INFINITY,
            acts: VecDeque::with_capacity(ACTS),
            act_seq: 0,
            resuming: false,
            me_kept: [(0, [0; MAX_FIELDS]); ME_KEPT as usize],
            told: None,
            predicted: [(0, G::Me::default()); HISTORY],
            error: ([0.0; MAX_FIELDS], 0.0),
            pace: [0.0; MAX_FIELDS],
            things: vec![Thing::new(); G::MAX_ENTITIES],
            events: VecDeque::with_capacity(2 * EVENT_WINDOW),
            early: vec![None; EVENT_WINDOW],
            event_next: 0,
            events_missed: 0,
            event_gaps: 0,
            scratch: Scratch {
                things: Vec::with_capacity(G::MAX_ENTITIES),
                events: Vec::with_capacity(EVENT_WINDOW),
            },
            missed: 0,
            correction: 0.0,
            passed: [0; 3],
            unsaid: false,
            acked: f64::NEG_INFINITY,
        }
    }

    /// Takes a datagram that came at `now`. An error means it wasn't one of ours, and nothing of it
    /// was taken.
    pub fn receive(&mut self, bytes: &[u8], now: f64) -> Result<(), DecodeError> {
        let took = self.take(bytes, now);
        let why = match took {
            Ok(true) => {
                self.unsaid = true;
                return Ok(());
            }
            Ok(false) => 0,
            Err(DecodeError::NoBaseline) => 1,
            Err(_) => 2,
        };
        self.passed[why] = self.passed[why].saturating_add(1);
        took.map(|_| ())
    }

    /// Whether it was taken: not if a newer one had been.
    fn take(&mut self, bytes: &[u8], now: f64) -> Result<bool, DecodeError> {
        let mut r = BitReader::new(bytes);
        let h = Header::read(&mut r)?;
        let verdict = self.ack.check(h.stream, h.seq, h.tick);
        let fresh = match verdict {
            Verdict::Stale => return Ok(false),
            Verdict::NewStream(_) => true,
            Verdict::Next(_) | Verdict::Unsequenced => false,
        };
        let me = if h.has_me { Some(self.read_me(&mut r, h.tick, fresh)?) } else { None };
        self.scratch.events.clear();
        if h.has_me {
            self.read_events(&mut r, h.tick)?;
        }
        self.read_things(&mut r, fresh)?;

        // All of it is good.
        if fresh {
            // Acts still held are for the seat this client had, and are let go with it, unless
            // it is the same seat on a new line ([`resume`](Self::resume)): then those the
            // server has not done are sent again, under the numbers they have.
            self.start_over();
            if !std::mem::take(&mut self.resuming) {
                self.acts.clear();
            }
            while self.acts.front().is_some_and(|a| h.act_next.wrapping_sub(a.seq) as i16 > 0) {
                self.acts.pop_front();
            }
            // The next act is numbered as the server counts them: from the start in a new seat,
            // and on from those done in one taken back.
            self.act_seq = self.acts.back().map_or(h.act_next, |a| a.seq.wrapping_add(1));
        }
        self.ack.commit(h.stream, verdict, h.tick);
        // One that came before an earlier one is kept, whatever its number past the next, so
        // taking this datagram is having every event in it. One had already is passed over.
        for (n, tick, what) in self.scratch.events.drain(..) {
            let slot = &mut self.early[usize::from(n) % EVENT_WINDOW];
            if usize::from(n.wrapping_sub(self.event_next)) < EVENT_WINDOW && slot.is_none() {
                *slot =
                    Some((tick, what.map_or_else(Heard::Missed, |w| Heard::Event(G::Event::from_words(&w)))));
            }
        }
        while let Some(e) = self.early[usize::from(self.event_next) % EVENT_WINDOW].take() {
            self.event_next = self.event_next.wrapping_add(1);
            self.events.push_back(e);
        }
        for (id, place, w) in self.scratch.things.drain(..) {
            self.things[usize::from(id)].take(h.tick, place, w.as_ref());
        }
        if let Some(w) = me {
            while self.acts.front().is_some_and(|a| h.act_next.wrapping_sub(a.seq) as i16 > 0) {
                self.acts.pop_front();
            }
            self.missed = h.missed;
            let ms = (now * 1000.0) as u64 as u16;
            let rtt = (self.newest != 0 && h.hold_ms < 1_023)
                .then(|| (f64::from(ms.wrapping_sub(h.time_echo)) - f64::from(h.hold_ms)) / 1000.0);
            let said = Said { depth: h.depth, held: f64::from(h.hold_ms) / 1000.0 };
            self.clock.on_snapshot(h.tick, now, rtt, said);
            self.me_kept[(h.tick % ME_KEPT) as usize] = (h.tick, w);
            self.correct(h.tick, G::Me::from_words(&w), now);
        }
        Ok(true)
    }

    fn read_me(&mut self, r: &mut BitReader<'_>, tick: u32, fresh: bool) -> Result<Words, DecodeError> {
        let base = if r.read_bool() {
            let at = tick.wrapping_sub(r.read_bits(ME_BACK_BITS));
            let (t, w) = self.me_kept[(at % ME_KEPT) as usize];
            if t != at || fresh {
                return Err(DecodeError::NoBaseline);
            }
            w
        } else {
            [0; MAX_FIELDS]
        };
        record::read::<G::Me>(r, &base)
    }

    /// Runs of events, until an empty one.
    fn read_events(&mut self, r: &mut BitReader<'_>, tick: u32) -> Result<(), DecodeError> {
        loop {
            let n = r.read_bits(EVENT_COUNT_BITS);
            if n == 0 {
                return if r.overflowed() { Err(DecodeError::Truncated) } else { Ok(()) };
            }
            let first = r.read_u16();
            for k in 0..n {
                // More than are ever waiting is not a datagram of ours.
                if self.scratch.events.len() == EVENT_WINDOW {
                    return Err(DecodeError::Invalid);
                }
                let at = tick.saturating_sub(r.read_bits(EVENT_BACK_BITS));
                let what = if r.read_bool() {
                    Err(r.read_bits(EVENT_GAP_BITS))
                } else {
                    Ok(record::read::<G::Event>(r, &[0; MAX_FIELDS])?)
                };
                self.scratch.events.push((first.wrapping_add(k as u16), at, what));
            }
        }
    }

    fn read_things(&mut self, r: &mut BitReader<'_>, fresh: bool) -> Result<(), DecodeError> {
        self.scratch.things.clear();
        while r.read_bool() {
            let id = r.read_bits(id_bits(G::MAX_ENTITIES)) as usize;
            let place = Place::read(r);
            let there = r.read_bool();
            if id >= G::MAX_ENTITIES || self.scratch.things.len() == G::MAX_ENTITIES {
                return Err(DecodeError::Invalid);
            }
            let words = if there {
                let base = if r.read_bool() {
                    let slot = r.read_bits(SLOT_BITS) as usize;
                    let held = if fresh { None } else { self.things[id].base(slot) };
                    *held.ok_or(DecodeError::NoBaseline)?
                } else {
                    [0; MAX_FIELDS]
                };
                Some(record::read::<G::Entity>(r, &base)?)
            } else {
                None
            };
            self.scratch.things.push((id as u16, place, words));
        }
        if r.overflowed() { Err(DecodeError::Truncated) } else { Ok(()) }
    }

    /// A new seat: nothing held is of this match. (But the acts: the caller's to keep or not.)
    fn start_over(&mut self) {
        self.clock = Clock::new(G::TICK_HZ);
        self.newest = 0;
        self.inputs.fill((0, G::Input::default()));
        self.predicted.fill((0, G::Me::default()));
        self.me_kept.fill((0, [0; MAX_FIELDS]));
        self.told = None;
        self.error.0 = [0.0; MAX_FIELDS];
        self.pace = [0.0; MAX_FIELDS];
        self.things.fill(Thing::new());
        self.events.clear();
        self.early.fill(None);
        self.event_next = 0;
    }

    /// The line has gone and the same seat is being taken back on another (the server keeps it:
    /// [`Game::HOLD_SECS`]). When the new line's first datagram comes, everything is learnt
    /// again from it as for any new seat, but the acts this client still holds are kept, and go
    /// on being sent until the server says they are done: each is done once, though the line it
    /// was first sent on is gone. Without this they are let go, as for a seat in another match.
    pub fn resume(&mut self) {
        self.resuming = true;
    }

    /// Acts made and not yet known to be done.
    pub fn acts_waiting(&self) -> usize {
        self.acts.len()
    }

    /// The server's word on the player at `tick`: what they've done since is done again from there.
    fn correct(&mut self, tick: u32, me: G::Me, now: f64) {
        let before = self.predicted[self.newest as usize % HISTORY];
        self.told = Some((tick, me));
        self.replay();
        let after = self.predicted[self.newest as usize % HISTORY];
        // (Not predicted as far as the newest input, before or now: there is nothing to compare,
        // and they are drawn where they are found to be.)
        if before.0 != self.newest || after.0 != self.newest || self.newest <= tick {
            return;
        }
        let after = after.1;
        if G::me_jumped(&before.1, &after) {
            self.error.0 = [0.0; MAX_FIELDS];
            return;
        }
        let (was, is) = (floats(&before.1), floats(&after));
        let left = self.error_left(now);
        let blends = <G::Me as Record>::BLENDS;
        let off = |k: usize| match blends[k] {
            Blend::Step => 0.0,
            Blend::Line => was[k] - is[k],
            Blend::Turn => record::short_way(is[k], was[k]),
        };
        self.correction = (0..blends.len()).map(|k| off(k).abs()).sum();
        // No more is left to ease away than the player could have covered themselves in a
        // while: a correction past that is no misprediction (a respawn, a teleport, the way
        // back after a long stall), and a game that never said so in `me_jumped` would have it
        // drawn as a slide across the map. Nor do corrections pile up past it. One measure for
        // every field, the fastest of them: a player is pushed along ways they have not gone
        // themselves, and is eased there as along any other. One who has yet to move at all has
        // no measure, and is eased as ever.
        let lines = || (0..blends.len()).filter(|k| blends[*k] == Blend::Line);
        let pace = lines().map(|k| self.pace[k]).fold(0.0, f32::max);
        let most = if pace > 0.0 { CATCH_UP * G::TICK_HZ as f32 * pace } else { f32::INFINITY };
        // Put further than that along any of them, they are put: drawn there at once along all.
        if lines().any(|k| off(k).abs() > most) {
            self.error.0 = [0.0; MAX_FIELDS];
            return;
        }
        for k in 0..blends.len() {
            let e = left[k] + off(k);
            self.error.0[k] = if blends[k] == Blend::Line { e.clamp(-most, most) } else { e };
        }
        self.error.1 = now;
    }

    fn error_left(&self, now: f64) -> [f32; MAX_FIELDS] {
        let fade = (-SETTLE * (now - self.error.1).max(0.0)).exp() as f32;
        self.error.0.map(|e| e * fade)
    }

    /// Ticks the player is predicted on past the server's last word on them.
    fn horizon() -> u32 {
        ((PREDICT * f64::from(G::TICK_HZ)) as u32).clamp(1, HISTORY as u32 - 2)
    }

    /// The newest tick there is a prediction for: the newest input's, or as far as is predicted.
    fn foreseen(&self) -> u32 {
        self.told.map_or(self.newest, |(told, _)| self.newest.min(told.saturating_add(Self::horizon())))
    }

    /// Every tick from the server's last word to the newest, or as far as is predicted.
    fn replay(&mut self) {
        let Some((tick, mut me)) = self.told else { return };
        self.predicted[tick as usize % HISTORY] = (tick, me);
        let (mut last, mut missed) = (self.input_at(tick).unwrap_or_default(), 0);
        for t in tick + 1..=self.foreseen() {
            let i = match self.input_at(t) {
                Some(i) => {
                    (last, missed) = (i, 0);
                    i
                }
                None => {
                    missed += 1;
                    G::stand_in(&last, missed - 1)
                }
            };
            G::predict(&mut me, &i);
            self.predicted[t as usize % HISTORY] = (t, me);
        }
    }

    fn input_at(&self, t: u32) -> Option<G::Input> {
        let (at, i) = self.inputs[t as usize % HISTORY];
        (at == t).then_some(i)
    }

    /// Call every frame with what the player holds now. True when there is something to send.
    pub fn update(&mut self, now: f64, held: G::Input) -> bool {
        // A frame that took this long is the page stumbling (a slow page's all do, and the clock
        // takes one that stumbles again and again for what it is).
        let took = now - std::mem::replace(&mut self.seen, now);
        let stumbled = took > STUMBLE + 1.0 / f64::from(G::TICK_HZ);
        if !self.clock.synced() {
            return false;
        }
        let mut target = self.clock.input_tick(now).max(1);
        if self.newest == 0 || took > clock::AWAY {
            // Just seated, or the page made no frame for longer than any lead is: carry on from
            // now. What the server had in hand for the ticks up to here is nothing more lead
            // would have changed.
            self.newest = target - 1;
            self.clock.resumed(target, now);
        } else {
            // A frame in the page's stride, however long its stride is: what the server was short
            // of since the last is what more lead is for. So is a stumble, if the page keeps
            // making them.
            if stumbled {
                self.clock.stumbled(target, now);
            } else {
                self.clock.framed(now);
            }
            target = self.clock.input_tick(now).max(1);
            // After a stumble longer than a packet carries input for, the newest it carries:
            // those of them the lead still has ahead of the server are the player's own.
            self.newest = self.newest.max(target.saturating_sub(MAX_TICKS as u32));
        }
        if target <= self.newest {
            return false;
        }
        let held = held.crossed();
        // No further than the server's last word is good for: past that the input is made and
        // sent as ever, and the player is not moved on their own page until there is a newer.
        let far = self.told.map_or(target, |(told, _)| target.min(told.saturating_add(Self::horizon())));
        for t in self.newest + 1..=target {
            self.inputs[t as usize % HISTORY] = (t, held);
            let (at, mut me) = self.predicted[(t - 1) as usize % HISTORY];
            if at == t - 1 && t <= far {
                let was = floats(&me);
                G::predict(&mut me, &held);
                self.predicted[t as usize % HISTORY] = (t, me);
                for ((pace, is), was) in self.pace.iter_mut().zip(floats(&me)).zip(was) {
                    *pace = pace.max((is - was).abs());
                }
            }
        }
        let gap = self.predicted[far as usize % HISTORY].0 != far;
        self.newest = target;
        if gap {
            self.replay();
        }
        true
    }

    /// Does something once. False if too many are still unconfirmed.
    pub fn act(&mut self, act: G::Act) -> bool {
        if self.acts.len() == ACTS || !self.clock.synced() {
            return false;
        }
        self.acts.push_back(Stamped { seq: self.act_seq, tick: self.newest + 1, act });
        self.act_seq = self.act_seq.wrapping_add(1);
        true
    }

    /// The packet to send now, into `buf`: the bytes written.
    pub fn packet(&self, now: f64, buf: &mut [u8]) -> Option<usize> {
        if self.newest == 0 {
            return None;
        }
        let mut p = InputPacket::<G::Input, G::Act> {
            ack: self.ack.ack(),
            time_ms: (now * 1000.0) as u64 as u16,
            tick: self.newest,
            ..InputPacket::default()
        };
        while p.n_inputs < MAX_TICKS
            && let Some(i) = self.newest.checked_sub(p.n_inputs as u32).and_then(|t| self.input_at(t))
        {
            p.inputs[p.n_inputs] = i;
            p.n_inputs += 1;
        }
        for a in self.acts.iter().take(MAX_ACTS) {
            p.acts[p.n_acts] = *a;
            p.n_acts += 1;
        }
        fitted(p, buf)
    }

    /// What to send when a datagram has been taken and the page's frames have stopped (a tab out
    /// of view makes none, and goes on being handed what comes): word of what the page has, and
    /// the acts it still holds, with no input, since none was held. So the server is not left
    /// keeping everything for a player who has it. `None` while frames are being made (their
    /// packets say it), when nothing new was taken, or within half a tick of the last.
    ///
    /// And `None` once as many events wait here for a frame to hear them as the server would
    /// keep for a player: to answer for more would be to keep every event of an hour out of
    /// view and hand them all to the first frame back. From there the page is as one that
    /// answers nothing: the server keeps what it has room for, counts the rest, and says so
    /// when there are frames again ([`Heard::Missed`], then the game's [`Game::retell`]).
    ///
    /// Call it after [`receive`](Self::receive). It needs the page to run when a datagram
    /// comes, which a browser lets a hidden tab do; one it has frozen runs nothing, and says
    /// nothing until it is back.
    pub fn ack(&mut self, now: f64, buf: &mut [u8]) -> Option<usize> {
        let quiet = now - self.seen > QUIET && now - self.acked >= 0.5 / f64::from(G::TICK_HZ);
        if !self.unsaid || !quiet || self.ack.ack().0 == 0 || self.events.len() >= UNHEARD {
            return None;
        }
        let mut p = InputPacket::<G::Input, G::Act> {
            ack: self.ack.ack(),
            time_ms: (now * 1000.0) as u64 as u16,
            tick: self.newest,
            ..InputPacket::default()
        };
        for a in self.acts.iter().take(MAX_ACTS) {
            p.acts[p.n_acts] = *a;
            p.n_acts += 1;
        }
        (self.unsaid, self.acked) = (false, now);
        fitted(p, buf)
    }

    /// The player, as they are drawn at `now`.
    pub fn me(&self, now: f64) -> Option<G::Me> {
        let (told, me) = self.told?;
        let newest = self.foreseen();
        let at = self.clock.own_tick(now).clamp(f64::from(told), f64::from(newest.max(told)));
        let t = at.floor() as u32;
        let get = |t: u32| {
            let (at, m) = self.predicted[t as usize % HISTORY];
            (at == t).then_some(m)
        };
        let a = get(t).unwrap_or(me);
        let drawn = match get(t + 1) {
            Some(b) if t < newest && !G::me_jumped(&a, &b) => a.between(&b, at.fract() as f32),
            _ => a,
        };
        let mut f = floats(&drawn);
        for (f, e) in f.iter_mut().zip(self.error_left(now)) {
            *f += e;
        }
        Some(G::Me::from_floats(&f))
    }

    /// The player as predicted at the newest tick (or as far as they are predicted), not smoothed:
    /// what a rule on the page asks.
    pub fn me_now(&self) -> Option<G::Me> {
        let newest = self.foreseen();
        let (at, me) = self.predicted[newest as usize % HISTORY];
        if at == newest && at != 0 { Some(me) } else { self.told.map(|t| t.1) }
    }

    /// The server's last word on the player and the tick it was for, as it came: not for drawing.
    pub fn told(&self) -> Option<(u32, G::Me)> {
        self.told
    }

    /// Everything else, as it is drawn at `now`.
    pub fn things(&self, now: f64) -> impl Iterator<Item = (usize, G::Entity)> {
        let at = self.clock.view_tick(now);
        let blend = (BLEND * f64::from(G::TICK_HZ)).max(1.0);
        self.things.iter().enumerate().filter_map(move |(k, t)| Some((k, t.at(at, blend, G::jumped)?)))
    }

    /// The newest there is of every entity, with the tick it was so: not for drawing.
    pub fn newest_things(&self) -> impl Iterator<Item = (usize, u32, G::Entity)> {
        self.things.iter().enumerate().filter_map(|(k, t)| {
            let (tick, e) = t.track[t.n.checked_sub(1)?];
            Some((k, tick, e?))
        })
    }

    /// The next thing that happened, once what is drawn has got to it. Events the server never
    /// sent are passed over here and counted in [`health`](Self::health): [`heard`](Self::heard)
    /// says where they were.
    pub fn event(&mut self, now: f64) -> Option<G::Event> {
        loop {
            if let Heard::Event(e) = self.heard(now)? {
                return Some(e);
            }
        }
    }

    /// The next thing that happened or that this player missed, once what is drawn has got to it.
    pub fn heard(&mut self, now: f64) -> Option<Heard<G::Event>> {
        let due = self.events.front().is_some_and(|(t, _)| f64::from(*t) <= self.clock.view_tick(now));
        let heard = if due { self.events.pop_front()?.1 } else { return None };
        if let Heard::Missed(n) = heard {
            self.events_missed = self.events_missed.saturating_add(n);
            self.event_gaps += 1;
        }
        Some(heard)
    }

    /// The tick of the newest snapshot, and of the newest input.
    pub fn ticks(&self) -> (u32, u32) {
        (self.ack.tick(), self.newest)
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn health(&self) -> Health {
        Health {
            rtt_ms: (self.clock.rtt * 1000.0) as f32,
            lead: self.clock.lead as f32,
            behind: self.clock.behind as f32,
            missed: self.missed,
            correction: self.correction,
            events_missed: self.events_missed,
            event_gaps: self.event_gaps,
            silent_ms: if self.told.is_some() { (self.clock.silent(self.seen) * 1000.0) as f32 } else { 0.0 },
            stale: self.told.is_some_and(|(told, _)| self.newest > told.saturating_add(Self::horizon())),
            late: self.passed[0],
            no_baseline: self.passed[1],
            refused: self.passed[2],
        }
    }
}
