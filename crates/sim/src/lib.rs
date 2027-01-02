//! What a game is to the kit: one [`Game`], written once.
//!
//! The same code runs in three places: on a server, in each player's page for the part they
//! predict, and whole inside one browser tab. So a step may depend on nothing but the game and its
//! inputs: no clock, no thread, no `HashMap` order, and floats through [`math`].

#![forbid(unsafe_code)]

pub mod math;
pub mod rng;

pub use netkit_wire as wire;
pub use netkit_wire::{Record, record};
pub use rng::{Pcg32, Salt};

use wire::record::pack;

/// Who sits in a seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    Person,
    Bot,
}

/// A multiplayer game.
pub trait Game: Sized + 'static {
    /// Its name, in small letters: a page and a server of two games don't play together.
    const NAME: &'static str;
    /// The most players in a room.
    const SEATS: usize;
    /// Steps a second.
    const TICK_HZ: u32 = 30;
    /// Entity numbers run from 0 to one less than this (65,536 at most). It counts everything
    /// [`view`](Self::view) may put: players and coins and shots together.
    const MAX_ENTITIES: usize = 256;
    /// Numbers the page needs too (how big the field is, how long a dash lasts), so they are
    /// written once: `kit.facts.field` there.
    const PAGE: &'static [(&'static str, f32)] = &[];
    /// How many [`act`](Self::act)s a second a seat is let do, and how many in one tick. One that
    /// comes faster waits its turn, in order, and none is dropped: so a page can't run a window of
    /// acts every tick. What a seat doesn't use it keeps, up to the 32 acts a page can hold, so
    /// acts a bad line held up are all done when they come (over a few ticks), and a seat that
    /// rested may do that many before the pace holds it. Raise them for a game whose players do
    /// act faster (at least one of each).
    const ACTS_A_SECOND: u32 = 10;
    const ACTS_AT_ONCE: u32 = 4;
    /// How many seconds a seat is kept for a player whose line has gone (a tunnel, a change of
    /// network, a laptop's lid), before it is given up as it is at once when this is 0. While it
    /// is kept they are still in the game, neither [`leave`](Self::leave) nor
    /// [`join`](Self::join) is called, and each tick's input is what [`stand_in`](Self::stand_in)
    /// makes of their last, as for any tick whose input never came. Their page dials again by
    /// itself and takes the seat back with the token it was given when it sat down; nobody else
    /// can. Only a line that has gone starts this: one that is slow, or silent, is never touched.
    const HOLD_SECS: u32 = 0;

    /// What a player is holding this tick: a stick, keys down. Sent every tick, many times over.
    /// For a press, say the key is down and act on the tick it wasn't down before. No `float` field
    /// here or in [`Act`](Self::Act) (it would not compile): a `range` arrives between its ends
    /// whatever a page sends.
    type Input: Record;
    /// Something a player does once: buy this, pick that. Each arrives, once, in order. `()` for none.
    type Act: Record;
    /// A player's own state, sent to them alone: what [`predict`](Self::predict) moves (as `float`
    /// fields, which cross exactly), what only they should know, and what everyone may (the round's
    /// clock, who leads): a field that didn't change costs a bit or less.
    type Me: Record;
    /// A thing in the world, as someone else sees it. There is one record for every sort of thing:
    /// give it a `kind`, and each sort its own run of numbers.
    type Entity: Record;
    /// Something that happened: a goal, a hit. Each arrives, once, in order, or the player is told
    /// how many did not ([`retell`](Self::retell)). It is an instant: what must still be true
    /// later goes in [`Me`](Self::Me) or an entity. `()` for none.
    type Event: Record;

    fn new(seed: u64) -> Self;

    /// The room's secret, handed over once, before anyone sits: keep it if the game rolls
    /// anything that must stay hidden until it shows, and roll those with [`Salt::draw`]. It is
    /// the game's alone: put nothing of it in a record, an event or a log, and leave it out of
    /// [`hash`](Self::hash) (a match is its seed, its salt and its inputs; the hash is what
    /// they came to). A match in one tab, and a test's `Room::new`, hands over the one
    /// `Salt::default()` is: nothing there is hidden from whoever runs it.
    fn salted(&mut self, _salt: Salt) {}

    /// Someone takes a seat, or gives it up.
    fn join(&mut self, _seat: usize, _who: Who) {}
    fn leave(&mut self, _seat: usize) {}

    /// A player's act, before the step it falls in.
    fn act(&mut self, _seat: usize, _act: &Self::Act, _events: &mut Events<Self::Event>) {}

    /// One step. `inputs` has one for every seat; an empty seat's is `Input::default()`.
    fn step(&mut self, inputs: &[Self::Input], events: &mut Events<Self::Event>);

    /// What `seat` hears of an event it is told: all of it (as here), a form with less in it (a
    /// shot heard and not placed), or `None`. Asked for each player an event is for, on the tick
    /// it happened, whether it was told to all or to one: so one rule says who may know, and
    /// [`Events::all`] of something a hidden player did gives nobody away. Like
    /// [`view`](Self::view), what is left out here never leaves the server. (One thing does: past
    /// the 1,024 events a step may tell, an event told to all is not kept to ask this of, and
    /// everyone is told they missed one. One told to a seat is counted for that seat alone.)
    fn hears(&self, _seat: usize, event: &Self::Event) -> Option<Self::Event> {
        Some(*event)
    }

    /// `seat` was owed more events than a player may have waiting (they answered nothing for a
    /// long while, or a step told more than there is room for), so some were never sent. Their
    /// page has been told how many, in their place; nobody is removed for it. Tell here, again,
    /// what those events carried that is still so (the score, whose turn it is): it goes to that
    /// seat alone, after the gap, whoever it is addressed to. Keep it short: the gap and all of
    /// this go together, so the more is told here the emptier the player's outbox must be first
    /// (this may be asked more than once before it is), and past 1,023 the rest is not told
    /// (`Stats::retold_dropped` counts them; it opens no new gap). The game can't be changed from
    /// here, so it plays the same whatever the line did.
    fn retell(&self, _seat: usize, _events: &mut Events<Self::Event>) {}

    /// What `seat` may see now. **What isn't put here never leaves the server**, so hidden things
    /// stay hidden however a player changes their page.
    fn view(&self, seat: usize, see: &mut View<'_, Self::Entity>);

    /// `seat`'s own state now.
    fn me(&self, seat: usize) -> Self::Me;

    /// One step of a player's own state, run on their page before the server has answered: the
    /// same code [`step`](Self::step) moves them with, so what they see is what happens.
    fn predict(_me: &mut Self::Me, _input: &Self::Input) {}

    /// What a bot in `seat` holds this tick. It is handed the whole game: look only at what a
    /// player there could see, or it cheats.
    fn bot(&self, _seat: usize) -> Self::Input {
        Self::Input::default()
    }

    /// What a bot in `seat` does once this tick, if anything: its [`act`](Self::act).
    fn bot_act(&self, _seat: usize) -> Option<Self::Act> {
        None
    }

    /// The input for a tick whose own never came: the last one that did, for the first few ticks
    /// `missed`, then hands off. What it answers reaches [`step`](Self::step) as it would
    /// cross, as a bot's does: a `range` on one of its steps.
    fn stand_in(last: &Self::Input, missed: u32) -> Self::Input {
        if missed < 4 { *last } else { Self::Input::default() }
    }

    /// Whether an entity (or the player) went from one place to the other at once, rather than
    /// along the way between: a teleport, a respawn. It is then drawn at one and then the other.
    fn jumped(_from: &Self::Entity, _to: &Self::Entity) -> bool {
        false
    }
    /// The same for the player's own state, asked of where their page had them and where the
    /// server's word puts them. Without it the kit still draws them there at once when a field
    /// is further off than their own input has ever moved it in a second, and eases away
    /// anything less: say here what is a jump in your game's own distances (Tag: 4 units).
    fn me_jumped(_from: &Self::Me, _to: &Self::Me) -> bool {
        false
    }

    /// Everything that matters, as one number ([`Hasher`]): two machines that agree on it are
    /// playing the same game.
    fn hash(&self) -> u64;
}

/// What happened in a step, and who is told.
#[derive(Debug)]
pub struct Events<E> {
    list: Vec<(Option<usize>, E)>,
    room: usize,
    lost: u32,
    /// Of those lost, the ones told to one seat, by seat; and the ones told to all.
    lost_to: Vec<u32>,
    lost_to_all: u32,
}

impl<E: Record> Events<E> {
    pub fn with_room_for(n: usize) -> Self {
        Self { list: Vec::with_capacity(n), room: n, lost: 0, lost_to: Vec::new(), lost_to_all: 0 }
    }

    /// The same, and it remembers whom what it had no room for was told to, among `seats` seats:
    /// [`lost_for`](Self::lost_for). A room's list is one of these.
    pub fn for_seats(mut self, seats: usize) -> Self {
        self.lost_to = vec![0; seats];
        self
    }

    /// Tells everyone [`Game::hears`] lets hear it. Ask first whether everyone may know.
    pub fn all(&mut self, e: E) {
        self.push(None, e);
    }

    /// Tells one player.
    pub fn to(&mut self, seat: usize, e: E) {
        self.push(Some(seat), e);
    }

    fn push(&mut self, to: Option<usize>, e: E) {
        // Full means hundreds in one step; the rest are counted rather than grow in the tick.
        if self.list.len() < self.room {
            self.list.push((to, e));
        } else {
            self.lost = self.lost.saturating_add(1);
            let known = !self.lost_to.is_empty();
            match to {
                // (A seat there is none of is nobody's to miss.)
                Some(seat) if known => {
                    if let Some(n) = self.lost_to.get_mut(seat) {
                        *n = n.saturating_add(1);
                    }
                }
                _ => self.lost_to_all = self.lost_to_all.saturating_add(1),
            }
        }
    }

    /// Events there was no room for since the list was cleared. A room tells its players so; a
    /// test that finds any here wants a longer list.
    pub fn lost(&self) -> u32 {
        self.lost
    }

    /// Of those, the ones `seat` was told: to it alone, or to all. One told to another seat is
    /// not among them, so nobody learns from a full list what was kept from them. (A list not
    /// made [`for_seats`](Self::for_seats) doesn't know whom each was for: all of them.)
    pub fn lost_for(&self, seat: usize) -> u32 {
        self.lost_to_all.saturating_add(self.lost_to.get(seat).copied().unwrap_or(0))
    }

    pub fn clear(&mut self) {
        self.list.clear();
        self.lost_to.fill(0);
        (self.lost, self.lost_to_all) = (0, 0);
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Option<usize>, E)> {
        self.list.iter()
    }
}

/// What one player sees: filled by [`Game::view`].
pub struct View<'a, E: Record> {
    slate: &'a mut Slate<E>,
    shown: &'a mut Shown,
}

impl<'a, E: Record> View<'a, E> {
    /// Over a wiped `slate`, for the seat that was last shown what `shown` holds.
    pub fn new(slate: &'a mut Slate<E>, shown: &'a mut Shown) -> Self {
        slate.wipe();
        core::mem::swap(&mut shown.was, &mut shown.now);
        shown.now.fill(0);
        Self { slate, shown }
    }

    /// Whether entity `id` was put for this seat the last time it was shown anything: so a
    /// thing at the edge of sight can be kept until it is well past it, and not come and go
    /// with every step across (`near(a) || see.was(id) && a_little_further(a)`). False for a
    /// seat just taken, or taken back on a new line. It says what [`Game::view`] put, whether
    /// or not any of it arrived, and the game is never changed by it. (A seat whose line holds
    /// more than it carries is shown one tick in four: this is the last it was shown.)
    pub fn was(&self, id: usize) -> bool {
        self.shown.was.get(id / 64).is_some_and(|w| w & 1 << (id % 64) != 0)
    }

    /// Shows entity `id`. The same thing keeps the same number.
    pub fn put(&mut self, id: usize, e: &E) {
        self.put_first(id, e, 1.0);
    }

    /// Shows it with a weight: when a tick doesn't fit in its datagrams, heavier goes first, and
    /// what waited gets heavier. Something like `1.0 / (1.0 + distance)`.
    pub fn put_first(&mut self, id: usize, e: &E, weight: f32) {
        let s = &mut *self.slate;
        // Loud, or it is a coin nobody can see and no test that says why.
        assert!(id < s.weight.len(), "entity {id} is past MAX_ENTITIES ({}): raise it", s.weight.len());
        if s.weight[id] == 0.0 {
            s.put.push(id as u32);
            self.shown.now[id / 64] |= 1 << (id % 64);
        }
        s.weight[id] = weight.max(1e-6);
        // Shown before as the very same record, its words are made already: what most players
        // see of a thing is what the others do, and a thing at rest is what it was last tick.
        // The same is `==`: a float that went from 0.0 to -0.0 keeps the sign it had until a
        // field of the record is another number.
        if s.packed[id] && s.last[id] == *e {
            return;
        }
        let w = pack(e);
        s.words[id * s.stride..][..s.stride].copy_from_slice(&w[..s.stride]);
        (s.last[id], s.packed[id]) = (*e, true);
    }
}

/// What one seat was shown the last time [`Game::view`] was asked for it, a bit an entity:
/// what [`View::was`] answers from. A room keeps one for each seat.
pub struct Shown {
    was: Vec<u64>,
    now: Vec<u64>,
}

impl Shown {
    pub fn new<G: Game>() -> Self {
        let words = G::MAX_ENTITIES.div_ceil(64);
        Self { was: vec![0; words], now: vec![0; words] }
    }

    /// Someone else has the seat, or the same player a page that knows nothing.
    pub fn forget(&mut self) {
        self.now.fill(0);
    }
}

/// Where a [`View`] is written: every entity's words, and a weight for each that is there.
pub struct Slate<E: Record> {
    stride: usize,
    words: Vec<u32>,
    weight: Vec<f32>,
    /// The entities that are there, in the order they were put.
    put: Vec<u32>,
    /// The record each entity's words were last made from, and whether they ever were: one put
    /// again as the same record, in this tick or a later one, is not packed again.
    last: Vec<E>,
    packed: Vec<bool>,
}

impl<E: Record> Slate<E> {
    pub fn new<G: Game<Entity = E>>() -> Self {
        let stride = <G::Entity as Record>::LEN;
        Self {
            stride,
            words: vec![0; stride * G::MAX_ENTITIES],
            weight: vec![0.0; G::MAX_ENTITIES],
            put: Vec::with_capacity(G::MAX_ENTITIES),
            last: vec![E::default(); G::MAX_ENTITIES],
            packed: vec![false; G::MAX_ENTITIES],
        }
    }

    /// Only what was put is taken away: a game that may have 65,536 things and has 50 pays for 50.
    fn wipe(&mut self) {
        for id in self.put.drain(..) {
            self.weight[id as usize] = 0.0;
        }
    }

    /// The entities that are there.
    pub fn ids(&self) -> &[u32] {
        &self.put
    }

    /// Entity `id`'s words and weight, if it is there.
    pub fn get(&self, id: usize) -> Option<(&[u32], f32)> {
        let w = self.weight[id];
        (w > 0.0).then(|| (&self.words[id * self.stride..][..self.stride], w))
    }
}

/// A game's state as one number (FNV-1a over 64 bits).
#[derive(Clone, Copy, Debug)]
pub struct Hasher(u64);

impl Default for Hasher {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher {
    pub fn u64(&mut self, v: u64) -> &mut Self {
        for b in v.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        self
    }

    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.u64(u64::from(v.to_bits()))
    }

    /// A record, exactly as it would cross.
    pub fn record<R: Record>(&mut self, r: &R) -> &mut Self {
        for w in &pack(r)[..R::LEN] {
            self.u64(u64::from(*w));
        }
        self
    }

    /// The dice, so two games about to roll differently are told apart.
    pub fn dice(&mut self, r: &Pcg32) -> &mut Self {
        self.u64(u64::from({ *r }.next_u32()))
    }

    pub fn finish(&self) -> u64 {
        self.0
    }
}

/// The game's name and the shape of all it sends, as a number. `netkit_room::rules` adds how it
/// plays.
pub fn shape<G: Game>() -> u64 {
    fn of<R: Record>(h: &mut Hasher) {
        h.u64(R::LEN as u64);
        for (n, w) in R::NAMES.iter().zip(R::WIDTHS) {
            for b in n.bytes() {
                h.u64(u64::from(b));
            }
            h.u64(u64::from(*w));
        }
        // The ends of a range change what its bits mean and not how many there are.
        h.record(&R::from_words(&[1; wire::MAX_FIELDS]));
        for f in floats(&R::from_words(&[1; wire::MAX_FIELDS])) {
            h.f32(f);
        }
    }
    let mut h = Hasher::default();
    for b in G::NAME.bytes() {
        h.u64(u64::from(b));
    }
    h.u64(u64::from(wire::WIRE_VERSION)).u64(G::SEATS as u64);
    h.u64(u64::from(G::TICK_HZ)).u64(G::MAX_ENTITIES as u64);
    of::<G::Input>(&mut h);
    of::<G::Act>(&mut h);
    of::<G::Me>(&mut h);
    of::<G::Entity>(&mut h);
    of::<G::Event>(&mut h);
    h.finish()
}

/// A record with something in every field, for a test's player to hold. (`float` fields are left at
/// zero: any bits at all is rarely what a game expects.)
pub fn anything<R: Record>(r: &mut Pcg32) -> R {
    let mut w = [0; wire::MAX_FIELDS];
    for (w, bits) in w.iter_mut().zip(R::WIDTHS) {
        *w = if *bits == 32 { 0 } else { r.next_u32() & ((1 << bits) - 1) };
    }
    R::from_words(&w)
}

/// A record's fields as the page has them; those past its length are zero.
pub fn floats<R: Record>(r: &R) -> [f32; wire::MAX_FIELDS] {
    let mut f = [0.0; wire::MAX_FIELDS];
    r.floats(&mut f);
    f
}
