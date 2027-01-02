//! One match: what players sent goes in, the game takes a step, and out comes what each player is
//! sent. It has no thread, no socket and no clock of its own, so a server runs it on a thread and a
//! browser tab runs it in a worker, the same code either way. After [`Room::new`] it allocates
//! nothing.

#![forbid(unsafe_code)]

mod inputs;
pub mod leaks;
mod replica;
pub mod tape;
#[doc(hidden)]
pub mod toy;

pub use inputs::{Inputs, Taken};
pub use replica::{GAP_ROOM, MAX_PARTS, OUTBOX, RETOLD, Replica};

use std::any::TypeId;
use std::sync::Mutex;

use netkit_sim::wire::input::InputPacket;
use netkit_sim::wire::pack;
use netkit_sim::wire::snapshot::Header;
use netkit_sim::wire::{DecodeError, MAX_FIELDS};
use netkit_sim::{Events, Game, Hasher, Record, Salt, Shown, Slate, View, Who, shape};
use tape::Tape;

/// Events one step may have.
const EVENTS_A_STEP: usize = 1024;
/// A seat that is behind ([`Replica::behind`]) is sent one tick in this many: for most lines
/// less than they carry, so what waits on them goes, and enough for the acks to say when it has.
const HELD_EVERY: u32 = 4;
/// How long a page may take to aim its inputs again after its line changed under it (s): every
/// tick of a run of stand-ins no longer than this is sent, behind or not.
const AIMS: u32 = 2;

/// What a room has sent and taken, all told.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub datagrams: u64,
    pub bytes: u64,
    pub records: u64,
    /// Of those, the ones that went whole: the entity was new to the player, or back in sight,
    /// or no record they are known to have is still kept to go against (their acks take longer
    /// than the 64 to 128 records the oldest kept one is behind).
    pub records_whole: u64,
    /// Ticks a player's own state went whole with one sent before it: no state they are known
    /// to have was within the 64 ticks kept (their acks take two seconds at 30 Hz).
    pub own_whole: u64,
    /// Events there was no room to keep: for a player with [`OUTBOX`] waiting already (one who
    /// has answered nothing for a long while), past what one step may tell, or while their seat
    /// was kept for them with no line to hear on ([`Room::hold`]). Each is counted for every
    /// player it was for, and each of them is told how many they missed.
    pub events_dropped: u64,
    /// Times a player was told they missed events: once for each run of them.
    pub event_gaps: u64,
    /// Events a game told again after a gap past the 1,023 there is room for
    /// ([`Game::retell`]): a game that tells that many again wants them in `Me` or an entity.
    pub retold_dropped: u64,
    /// Packets that weren't ones a page of ours writes.
    pub malformed: u64,
    /// Acts done later than their tick because their seat had spent all the pace gives it
    /// ([`Game::ACTS_A_SECOND`], and what it had saved): none is dropped. Acts a gap on the line
    /// held up are not among them if they were made at the pace, so many is a page that isn't ours
    /// or a game whose players do act faster.
    pub acts_deferred: u64,
    /// Packets none of whose inputs could be used: every tick they were for had been stepped
    /// already. A line that delays more than the buffer covers does this to an honest player
    /// (their page reads it as `missed`), so it is pressure and no fault.
    pub inputs_late: u64,
    /// Packets with inputs for ticks too far ahead to keep: a clock that has run away, or a
    /// page that isn't ours.
    pub inputs_ahead: u64,
    /// Acts numbered past all a page of ours holds unconfirmed: not kept. (One of ours sends an
    /// act until it is done, so it loses nothing by it.)
    pub acts_out_of_window: u64,
    /// Events that had no room in their tick's datagram and went in a later one: each is
    /// counted once for every tick it waited.
    pub events_held: u64,
    /// Entities with something new to say that had no room in their tick's datagrams, counted
    /// once for every tick they waited ([`View::put_first`] says which go first).
    pub records_held: u64,
    /// Ticks a player was sent nothing of because their line already held more than it had
    /// carried ([`Replica::behind`]): they are sent one tick in four until it has, and see the
    /// match a moment ago where they would see it seconds ago. Nothing is lost by it (events
    /// wait for the tick that is sent), and it is the line's doing and no fault of theirs. (A
    /// way down that grew half a second longer at once counts here too: sending less mends a
    /// line that is slow, not one that is long.)
    pub ticks_held: u64,
    /// 1 once the room's tape is broken ([`Room::taped`]): it was written faster than anyone
    /// took it away, so it stops there and says so. The match goes on as it would have.
    pub tape_broken: u64,
}

struct Seat<G: Game> {
    who: Option<Who>,
    /// Kept for a player whose line has gone ([`Room::hold`]): stepped, and sent nothing.
    away: bool,
    /// Events they would have heard meanwhile: they are told how many when they are back.
    unheard: u32,
    inputs: Inputs<G>,
    replica: Replica<G>,
    /// What they were last shown ([`View::was`]).
    shown: Shown,
}

pub struct Room<G: Game> {
    game: G,
    tick: u32,
    bots: bool,
    seats: Vec<Seat<G>>,
    held: Vec<G::Input>,
    events: Events<G::Event>,
    /// What the game tells again to a player who missed events.
    again: Events<G::Event>,
    slate: Slate<G::Entity>,
    stats: Stats,
    /// The match as it is written down, if it is ([`Room::taped`]).
    tape: Option<Tape>,
}

impl<G: Game> Room<G> {
    /// A new match. With `bots`, every seat nobody holds is played by one.
    ///
    /// There is no room for a game whose players would send a `float`, in what they hold or in
    /// what they do: it does not compile.
    ///
    /// ```compile_fail
    /// # use netkit_sim::record as sent;
    /// sent! { struct Stick { x: float } }
    /// sent! { struct Throw { power: range(0.0, 1.0, 8) } }
    /// # use netkit_room::Room;
    /// # use netkit_sim::{Events, Game, View, record};
    /// record! { struct Thing { x: range(-1.0, 1.0, 8) } }
    /// struct Drift;
    /// impl Game for Drift {
    ///     const NAME: &'static str = "drift";
    ///     const SEATS: usize = 2;
    ///     type Input = Stick;
    ///     type Act = Throw;
    ///     type Me = Thing;
    ///     type Entity = Thing;
    ///     type Event = ();
    ///     fn new(_: u64) -> Self {
    ///         Drift
    ///     }
    ///     fn step(&mut self, _: &[Stick], _: &mut Events<()>) {}
    ///     fn view(&self, _: usize, _: &mut View<'_, Thing>) {}
    ///     fn me(&self, _: usize) -> Thing {
    ///         Thing::default()
    ///     }
    ///     fn hash(&self) -> u64 {
    ///         0
    ///     }
    /// }
    /// let _ = Room::<Drift>::new(1, false);
    /// ```
    /// ```compile_fail
    /// # use netkit_sim::record as sent;
    /// sent! { struct Stick { x: range(-1.0, 1.0, 8) } }
    /// sent! { struct Throw { power: float } }
    /// # use netkit_room::Room;
    /// # use netkit_sim::{Events, Game, View, record};
    /// record! { struct Thing { x: range(-1.0, 1.0, 8) } }
    /// struct Drift;
    /// impl Game for Drift {
    ///     const NAME: &'static str = "drift";
    ///     const SEATS: usize = 2;
    ///     type Input = Stick;
    ///     type Act = Throw;
    ///     type Me = Thing;
    ///     type Entity = Thing;
    ///     type Event = ();
    ///     fn new(_: u64) -> Self {
    ///         Drift
    ///     }
    ///     fn step(&mut self, _: &[Stick], _: &mut Events<()>) {}
    ///     fn view(&self, _: usize, _: &mut View<'_, Thing>) {}
    ///     fn me(&self, _: usize) -> Thing {
    ///         Thing::default()
    ///     }
    ///     fn hash(&self) -> u64 {
    ///         0
    ///     }
    /// }
    /// let _ = Room::<Drift>::new(1, false);
    /// ```
    ///
    /// The same game with a `range` in the float's place does:
    ///
    /// ```
    /// # use netkit_sim::record as sent;
    /// sent! { struct Stick { x: range(-1.0, 1.0, 8) } }
    /// sent! { struct Throw { power: range(0.0, 1.0, 8) } }
    /// # use netkit_room::Room;
    /// # use netkit_sim::{Events, Game, View, record};
    /// record! { struct Thing { x: range(-1.0, 1.0, 8) } }
    /// struct Drift;
    /// impl Game for Drift {
    ///     const NAME: &'static str = "drift";
    ///     const SEATS: usize = 2;
    ///     type Input = Stick;
    ///     type Act = Throw;
    ///     type Me = Thing;
    ///     type Entity = Thing;
    ///     type Event = ();
    ///     fn new(_: u64) -> Self {
    ///         Drift
    ///     }
    ///     fn step(&mut self, _: &[Stick], _: &mut Events<()>) {}
    ///     fn view(&self, _: usize, _: &mut View<'_, Thing>) {}
    ///     fn me(&self, _: usize) -> Thing {
    ///         Thing::default()
    ///     }
    ///     fn hash(&self) -> u64 {
    ///         0
    ///     }
    /// }
    /// let _ = Room::<Drift>::new(1, false);
    /// ```
    pub fn new(seed: u64, bots: bool) -> Self {
        Self::salted(seed, Salt::default(), bots, false)
    }

    /// The same match, written down as it is played ([`tape`]): its seed, who sits and leaves,
    /// and all the game is handed at every step. [`tape`](Self::tape) is what has been written,
    /// for the caller to take away now and then ([`took`](Self::took)); a room touches no file.
    /// It plays as one that is not taped does, to the bit.
    pub fn taped(seed: u64, bots: bool) -> Self {
        Self::salted(seed, Salt::default(), bots, true)
    }

    /// A match with a secret of its own, as a server makes one: `salt` is handed to the game
    /// before anyone sits ([`Game::salted`]), and written on the tape if the match is `taped`,
    /// and the room keeps it nowhere else. Nothing a room sends or counts is made from it; what
    /// the game makes of it is the game's to keep in.
    pub fn salted(seed: u64, salt: Salt, bots: bool, taped: bool) -> Self {
        // What players send comes inside its bounds, or there is no room to send it to.
        let () = InputPacket::<G::Input, G::Act>::BOUNDED;
        let mut game = G::new(seed);
        game.salted(salt);
        let mut room = Self {
            game,
            tick: 0,
            bots,
            seats: (0..G::SEATS)
                .map(|_| Seat {
                    who: None,
                    away: false,
                    unheard: 0,
                    inputs: Inputs::default(),
                    replica: Replica::new(),
                    shown: Shown::new::<G>(),
                })
                .collect(),
            held: vec![G::Input::default(); G::SEATS],
            events: Events::with_room_for(EVENTS_A_STEP).for_seats(G::SEATS),
            again: Events::with_room_for(RETOLD),
            slate: Slate::new::<G>(),
            stats: Stats::default(),
            tape: taped.then(|| Tape::new::<G>(seed, salt)),
        };
        if bots {
            (0..G::SEATS).for_each(|s| room.sit(s, Who::Bot));
        }
        room
    }

    fn sit(&mut self, seat: usize, who: Who) {
        self.seats[seat].who = Some(who);
        (self.seats[seat].away, self.seats[seat].unheard) = (false, 0);
        self.game.join(seat, who);
        if let Some(t) = &mut self.tape {
            t.join::<G>(seat, who);
        }
    }

    fn unsit(&mut self, seat: usize) {
        self.game.leave(seat);
        if let Some(t) = &mut self.tape {
            t.leave::<G>(seat);
        }
    }

    /// What has been written of the match and not yet taken: bytes to put after those taken
    /// before, in order. Nothing, for a room that is not [`taped`](Self::taped). What is left
    /// here has room for a few seconds of an ordinary match and for two of the largest steps
    /// there can be: a tape with no room for a step is broken off there
    /// ([`Stats::tape_broken`]), and the step is taken all the same.
    pub fn tape(&self) -> &[u8] {
        self.tape.as_ref().map_or(&[], Tape::bytes)
    }

    /// The first `n` bytes of [`tape`](Self::tape) are taken.
    pub fn took(&mut self, n: usize) {
        if let Some(t) = &mut self.tape {
            t.took(n);
        }
    }

    /// The match is over: the tape says so, with the tick and [`Game::hash`] it ended at. One
    /// that stops without this was cut short.
    pub fn end(&mut self) {
        if let Some(t) = &mut self.tape {
            t.end(self.tick, self.game.hash());
            self.stats.tape_broken = u64::from(t.broken);
        }
    }

    /// Seats a player: in an empty seat, or a bot's. `None` when people hold them all.
    pub fn join(&mut self) -> Option<usize> {
        let free = |w: Option<Who>| self.seats.iter().position(|s| s.who == w);
        let seat = free(None).or_else(|| free(Some(Who::Bot)))?;
        if self.seats[seat].who.is_some() {
            self.unsit(seat);
        }
        self.seats[seat].inputs = Inputs::default();
        self.seats[seat].replica.reset();
        self.seats[seat].shown.forget();
        self.sit(seat, Who::Person);
        Some(seat)
    }

    /// A player is gone; a bot takes over, if this room has them.
    pub fn leave(&mut self, seat: usize) {
        if self.seats[seat].who != Some(Who::Person) {
            return;
        }
        self.unsit(seat);
        self.seats[seat].who = None;
        (self.seats[seat].away, self.seats[seat].unheard) = (false, 0);
        // What they did a few ticks ahead goes with them, or whoever sits here next does it.
        self.seats[seat].inputs = Inputs::default();
        if self.bots {
            self.sit(seat, Who::Bot);
        }
    }

    /// The line of the player in `seat` carries datagrams of `bytes` at most: theirs are made no
    /// larger (and never larger than the kit's own). Said after [`join`](Self::join) or
    /// [`back`](Self::back), which forget it. False if that is less than the game can be sent
    /// in ([`Replica::LEAST`]): they are then sent datagrams of that size.
    pub fn limit(&mut self, seat: usize, bytes: usize) -> bool {
        self.seats[seat].replica.limit(bytes)
    }

    /// The player in `seat` has lost their line, and the seat is kept for them: they stay in
    /// the game (it is told nothing), stepped with what [`Game::stand_in`] makes of their last
    /// input, and nothing is made to send them. Then [`back`](Self::back), or
    /// [`leave`](Self::leave) when they have been waited for long enough: that is the caller's
    /// clock, a room has none.
    pub fn hold(&mut self, seat: usize) {
        let s = &mut self.seats[seat];
        if s.who == Some(Who::Person) {
            s.away = true;
            if let Some(t) = &mut self.tape {
                t.hold::<G>(seat);
            }
        }
    }

    /// The player in `seat` is on a new line (whether or not the seat was on
    /// [`hold`](Self::hold)): everything is told again from the start, as to a page that knows
    /// nothing, and the count of what they are not known to have heard goes first ([`Game::retell`]
    /// follows it): what was told while they were away, and what was waiting for them when the
    /// old line was given up, whether or not that line had been found gone by then. (An event
    /// that did arrive on the old line's last moments and was never acked is in the count too:
    /// counted once too often, never passed over.) What they are in the game is as they left
    /// it, and so is the count of their acts: one their page still holds is done once, whichever
    /// line it comes on. False if nobody holds that seat.
    pub fn back(&mut self, seat: usize) -> bool {
        let s = &mut self.seats[seat];
        if s.who != Some(Who::Person) {
            return false;
        }
        // What they held on the old line is not held on the new; their acts go on as numbered.
        s.inputs.new_line();
        let (waiting, counted) = s.replica.unheard();
        s.replica.reset();
        s.shown.forget();
        s.replica.owe(counted);
        let unheard = s.unheard.saturating_add(waiting);
        if unheard > 0 {
            s.replica.miss(unheard, &mut self.stats);
        }
        (s.away, s.unheard) = (false, 0);
        if let Some(t) = &mut self.tape {
            t.back::<G>(seat);
        }
        true
    }

    /// Whether `seat` is kept for a player whose line has gone.
    pub fn away(&self, seat: usize) -> bool {
        self.seats[seat].away
    }

    /// A datagram from the player in `seat`, which came at `now_us`.
    pub fn receive(&mut self, seat: usize, bytes: &[u8], now_us: u64) -> Result<(), DecodeError> {
        let s = &mut self.seats[seat];
        if s.who != Some(Who::Person) || s.away {
            return Ok(());
        }
        let p = InputPacket::<G::Input, G::Act>::decode(bytes).inspect_err(|_| self.stats.malformed += 1)?;
        s.replica.on_ack(p.ack, p.time_ms, now_us);
        let took = s.inputs.take(&p, now_us, self.tick + 1);
        self.stats.inputs_late += u64::from(took.late);
        self.stats.inputs_ahead += u64::from(took.ahead);
        self.stats.acts_out_of_window += u64::from(took.acts_past);
        Ok(())
    }

    /// One step.
    pub fn step(&mut self) {
        let next = self.tick + 1;
        for (k, s) in self.seats.iter_mut().enumerate() {
            let held = match s.who {
                Some(Who::Person) => s.inputs.input(next),
                Some(Who::Bot) => self.game.bot(k),
                None => {
                    self.held[k] = G::Input::default();
                    continue;
                }
            };
            // Whoever holds it, the game is handed it as it crosses: a player's, a bot's, and
            // what stands in for one that never came. So its words are all of it, and a tape
            // of them plays the same match.
            let words = pack(&held);
            self.held[k] = G::Input::from_words(&words);
            if let Some(t) = &mut self.tape {
                t.input::<G>(k, &words);
            }
        }
        self.events.clear();
        // (An act likewise.)
        let (tape, events) = (&mut self.tape, &mut self.events);
        let mut act = |game: &mut G, k: usize, a: &G::Act| {
            let words = pack(a);
            game.act(k, &G::Act::from_words(&words), events);
            if let Some(t) = tape {
                t.act::<G>(k, &words);
            }
        };
        for (k, s) in self.seats.iter_mut().enumerate() {
            // As many as the seat's pace allows; the rest wait their turn, and are counted.
            while let Some(a) = s.inputs.act(next) {
                act(&mut self.game, k, &a);
            }
            self.stats.acts_deferred += u64::from(s.inputs.deferred());
            if s.who == Some(Who::Bot)
                && let Some(a) = self.game.bot_act(k)
            {
                act(&mut self.game, k, &a);
            }
        }
        self.game.step(&self.held, &mut self.events);
        self.tick = next;
        if let Some(t) = &mut self.tape {
            // What the game came to goes with the step once a second: where one played again
            // from the tape is held to it.
            t.step::<G>(next.is_multiple_of(G::TICK_HZ.max(1)).then(|| self.game.hash()));
            self.stats.tape_broken = u64::from(t.broken);
        }
        for (to, e) in self.events.iter() {
            for (k, s) in self.seats.iter_mut().enumerate() {
                if s.who == Some(Who::Person)
                    && to.is_none_or(|t| t == k)
                    && let Some(e) = self.game.hears(k, e)
                {
                    // Nothing is kept for someone with no line to hear it on: it is counted,
                    // and they are told the count when they are back.
                    if s.away {
                        s.unheard = s.unheard.saturating_add(1);
                    } else {
                        s.replica.event(next, &e, &mut self.stats);
                    }
                }
            }
        }
        for (k, s) in self.seats.iter_mut().enumerate() {
            if s.who != Some(Who::Person) {
                continue;
            }
            if s.away {
                s.unheard = s.unheard.saturating_add(self.events.lost_for(k));
                continue;
            }
            // Past what a step may tell, each player missed what was told to them or to all: one
            // told to someone else is not theirs to know of, even as a count.
            if self.events.lost_for(k) > 0 {
                s.replica.miss(self.events.lost_for(k), &mut self.stats);
            }
            // A player who missed events is told so once there is room to, and then whatever the
            // game has to say again, together or not yet. Nobody waits on them, and they keep
            // their seat.
            if s.replica.gap_due() {
                self.again.clear();
                self.game.retell(k, &mut self.again);
                if s.replica.gap(next, self.again.iter().count(), &mut self.stats) {
                    for (_, e) in self.again.iter() {
                        if let Some(e) = self.game.hears(k, e) {
                            s.replica.retold(next, &e);
                        }
                    }
                    // More than a player may have waiting was never going to fit: it is counted,
                    // and is not a gap of its own, or the gap would never close.
                    self.stats.retold_dropped += u64::from(self.again.lost());
                }
            }
        }
    }

    /// Hands `emit` what each player is sent after a step: a seat, and a datagram for it.
    pub fn send(&mut self, now_us: u64, emit: &mut dyn FnMut(usize, &[u8])) {
        for (k, s) in self.seats.iter_mut().enumerate() {
            // (Nobody on a seat's line: nothing is made for it.)
            if s.who != Some(Who::Person) || s.away {
                continue;
            }
            // More waits on their line than it has carried: three ticks in four are not added
            // to it, and cost no view and no datagram (each seat's fourth is its own). What
            // happened meanwhile goes with the next that is sent. All but a tick their input
            // was stood in for, which is sent whatever the line: it puts them right, and tells
            // their page how much earlier to send. A page that has not found that in two
            // seconds is not finding it by being told, and one with nobody at it never will.
            let run = s.inputs.stood_in();
            if s.replica.behind()
                && (run == 0 || run > AIMS * G::TICK_HZ)
                && !(self.tick + k as u32).is_multiple_of(HELD_EVERY)
            {
                self.stats.ticks_held += 1;
                continue;
            }
            self.game.view(k, &mut View::new(&mut self.slate, &mut s.shown));
            // With no packet of theirs to time by yet, the hold says so: as long as can be said.
            let (time_echo, held_us) =
                s.inputs.echo.map_or((0, u64::MAX), |(t, at)| (t, now_us.saturating_sub(at)));
            let head = Header {
                tick: self.tick,
                act_next: s.inputs.act_next,
                depth: s.inputs.depth(self.tick),
                missed: s.inputs.missed(),
                time_echo,
                hold_ms: (held_us / 1_000).min(1_023) as u16,
                ..Header::default()
            };
            s.replica.send(head, now_us, &self.game.me(k), &self.slate, &mut self.stats, &mut |b| emit(k, b));
        }
    }

    pub fn game(&self) -> &G {
        &self.game
    }

    /// Steps taken.
    pub fn tick(&self) -> u32 {
        self.tick
    }

    pub fn who(&self, seat: usize) -> Option<Who> {
        self.seats[seat].who
    }

    /// People in the room, those whose seats are kept for them among them.
    pub fn people(&self) -> usize {
        self.seats.iter().filter(|s| s.who == Some(Who::Person)).count()
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }
}

/// What `seat` can see, for a game's own tests: each entity's number, and it as it would arrive.
/// (As a seat shown nothing before sees it: [`View::was`] is false of everything.)
pub fn seen<G: Game>(game: &G, seat: usize) -> Vec<(usize, G::Entity)> {
    let mut slate = Slate::new::<G>();
    game.view(seat, &mut View::new(&mut slate, &mut Shown::new::<G>()));
    let whole = |w: &[u32]| {
        let mut all = [0; MAX_FIELDS];
        all[..w.len()].copy_from_slice(w);
        G::Entity::from_words(&all)
    };
    (0..G::MAX_ENTITIES).filter_map(|k| Some((k, whole(slate.get(k)?.0)))).collect()
}

/// A match of bots, as a number: `ticks` steps of the game, everything they do in it, and all of
/// it that [`Game::hash`] covers. Its salt is fixed and not nothing, so what the game rolls
/// by one is held to be the same on every machine too.
pub fn played<G: Game>(ticks: u32) -> u64 {
    let mut room = Room::<G>::salted(7, Salt::new(*b"the same on each"), true, false);
    (0..ticks).for_each(|_| room.step());
    room.game.hash()
}

/// What a page and a server compare when they meet: the shape of what they send, and a few seconds
/// of bots playing. A page built before a rule changed is told so, rather than having its player
/// pulled about for no reason they can see. (Worked out once for each game.)
pub fn rules<G: Game>() -> u64 {
    static KNOWN: Mutex<Vec<(TypeId, u64)>> = Mutex::new(Vec::new());
    let lock = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let id = TypeId::of::<G>();
    if let Some((_, r)) = lock().iter().find(|k| k.0 == id) {
        return *r;
    }
    let r = *Hasher::default().u64(shape::<G>()).u64(played::<G>(150));
    lock().push((id, r.finish()));
    r.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toy::{Pick, Toy};
    use netkit_sim::wire::input::Stamped;

    #[test]
    fn who_has_left_does_nothing_more() {
        for bots in [false, true] {
            let mut room = Room::<Toy>::new(1, bots);
            let seat = room.join().unwrap();
            room.step();
            // Done a few ticks ahead, as a player's acts are; then they go before it is due.
            let mut p = InputPacket::<crate::toy::Push, Pick> {
                tick: 5,
                n_inputs: 1,
                n_acts: 1,
                ..Default::default()
            };
            p.acts[0] = Stamped { seq: 0, tick: 5, act: Pick { what: 9 } };
            let mut buf = [0; 256];
            let n = p.encode(&mut buf).unwrap();
            room.receive(seat, &buf[..n], 0).unwrap();
            room.leave(seat);
            (0..8).for_each(|_| room.step());
            assert_eq!(room.game().at[seat].picked, 0, "bots {bots}");
        }
    }
}
