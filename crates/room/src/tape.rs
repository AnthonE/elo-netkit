//! A match written down as it is played, and played again from what was written.
//!
//! What is written is every call a room makes that changes its game: who sat and who left, each
//! act in the order it was done, and each step's input for every seat someone is in, as the room
//! handed it over (a stand-in's answer and a bot's among them). So nothing of how a room comes by
//! them is played again (lines, buffers, the pace of acts, bots): [`replay`] is a game, this
//! list, and [`Game::hash`] compared once a second and at the end.
//!
//! It is exact because a room hands its game only what the tape can say: each input and act goes
//! to the game as its words come back ([`Record::from_words`]), and those words are what is
//! written.
//!
//! The bytes: a header ([`VERSION`], [`rules`], the seed, the salt, the game's name), then frames, each
//! begun on a byte with three bits of what it is, and the bits left of its last byte 0. A tape
//! that stops with neither an end nor a break was cut short: its server was killed, or its game
//! panicked. Nothing is written after either, and nothing in it is a length or a tick's number,
//! so it is read from its start. Nor is there a sum over its bytes: a wrong bit shows as damage
//! (a frame nothing writes, a bit set where none is, bytes after the end) or as another match
//! at the next hash, and one that changes nothing the game is handed does not show.
//!
//! The seed and the salt are in it from its first bytes, and whoever has them knows every roll of
//! the match: a tape is not for a player's eyes while its match is played. (They are not kept
//! for its end, or a tape cut short could not be played again.) Once the match is over its
//! tape is where the salt is told: with it, anyone can play the match again and see that every
//! roll was the salt's.

use netkit_sim::wire::{BitReader, BitWriter, MAX_FIELDS, Words, fields, record};
use netkit_sim::{Events, Game, Record, Salt, Who};

use crate::{EVENTS_A_STEP, rules};

/// Raised with any change to what is written here, or to what a room does that is not written:
/// how many events a step may tell, when they are cleared.
pub const VERSION: u16 = 2;

const MAGIC: [u8; 4] = *b"NKTP";
/// The header before the game's name: the magic, the version, the rules, the seed, the salt,
/// the name's length.
const HEAD: usize = 4 + 2 + 8 + 8 + 16 + 1;

const KIND_BITS: u32 = 3;
// (Nothing writes 0: a run of zeros is not a tape.)
const TICK: u32 = 1;
const JOIN: u32 = 2;
const LEAVE: u32 = 3;
const HOLD: u32 = 4;
const BACK: u32 = 5;
const END: u32 = 6;
const BROKEN: u32 = 7;

/// Bits that say a seat.
const fn seat_bits<G: Game>() -> u32 {
    usize::BITS - (G::SEATS - 1).leading_zeros()
}

/// The most acts one step does: each seat's share, and a bot's own.
const fn acts_a_tick<G: Game>() -> usize {
    G::SEATS * (if G::ACTS_AT_ONCE == 0 { 1 } else { G::ACTS_AT_ONCE } as usize + 1)
}

/// The most bytes one step takes.
const fn most<G: Game>() -> usize {
    let input = fields::most(<G::Input as Record>::WIDTHS);
    let act = 1 + seat_bits::<G>() as usize + fields::most(<G::Act as Record>::WIDTHS);
    (KIND_BITS as usize + G::SEATS * input + acts_a_tick::<G>() * act + 2 + 64).div_ceil(8)
}

/// A room's tape: what it has written that nobody has taken yet.
pub(crate) struct Tape {
    buf: Box<[u8]>,
    len: usize,
    /// Seats someone is in.
    sat: Box<[bool]>,
    /// Each seat's input as last written, and this step's: a field that did not change is a bit
    /// or less.
    was: Box<[u32]>,
    now: Box<[u32]>,
    /// This step's acts in the order done: a seat, then the act's words.
    acts: Vec<u32>,
    pub broken: bool,
}

impl Tape {
    pub fn new<G: Game>(seed: u64, salt: Salt) -> Self {
        let name = &G::NAME.as_bytes()[..G::NAME.len().min(255)];
        let head = HEAD + name.len();
        // Every seat's first frame and two of the largest steps, or a few seconds of ordinary
        // ones: whoever takes it away has that long.
        let mut buf = vec![0; head + 3 * G::SEATS + (2 * most::<G>()).max(4096) + 1].into_boxed_slice();
        buf[..4].copy_from_slice(&MAGIC);
        buf[4..6].copy_from_slice(&VERSION.to_le_bytes());
        buf[6..14].copy_from_slice(&rules::<G>().to_le_bytes());
        buf[14..22].copy_from_slice(&seed.to_le_bytes());
        buf[22..38].copy_from_slice(&salt.bytes());
        buf[HEAD - 1] = name.len() as u8;
        buf[HEAD..head].copy_from_slice(name);
        let words = G::SEATS * <G::Input as Record>::LEN;
        Self {
            buf,
            len: head,
            sat: vec![false; G::SEATS].into(),
            was: vec![0; words].into(),
            now: vec![0; words].into(),
            acts: Vec::with_capacity(acts_a_tick::<G>() * (1 + <G::Act as Record>::LEN)),
            broken: false,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn took(&mut self, n: usize) {
        let n = n.min(self.len);
        self.buf.copy_within(n..self.len, 0);
        self.len -= n;
    }

    /// One frame, whole or not at all. With no room for it the tape is broken there, says so in
    /// the byte kept for that, and is written no more: the step that found it so is never held up.
    fn frame(&mut self, write: impl FnOnce(&mut BitWriter<'_>, &Self)) {
        if self.broken {
            return;
        }
        let end = self.buf.len() - 1;
        // (Taken out while it is written into: nothing is made for it.)
        let mut buf = std::mem::take(&mut self.buf);
        let mut w = BitWriter::new(&mut buf[self.len..end]);
        write(&mut w, self);
        let (n, fits) = (w.bytes_written(), !w.overflowed());
        self.buf = buf;
        if fits {
            self.len += n;
        } else {
            self.snap();
        }
    }

    fn snap(&mut self) {
        if !self.broken {
            self.broken = true;
            self.buf[self.len] = BROKEN as u8;
            self.len += 1;
        }
    }

    fn mark<G: Game>(&mut self, kind: u32, seat: usize) {
        self.frame(|w, _| {
            w.write_bits(kind, KIND_BITS);
            w.write_bits(seat as u32, seat_bits::<G>());
        });
    }

    pub fn join<G: Game>(&mut self, seat: usize, who: Who) {
        self.sat[seat] = true;
        self.frame(|w, _| {
            w.write_bits(JOIN, KIND_BITS);
            w.write_bits(seat as u32, seat_bits::<G>());
            w.write_bool(who == Who::Bot);
        });
    }

    pub fn leave<G: Game>(&mut self, seat: usize) {
        self.sat[seat] = false;
        self.mark::<G>(LEAVE, seat);
    }

    /// The game is told nothing of these two: they are there for whoever reads a tape to know
    /// whose line was down.
    pub fn hold<G: Game>(&mut self, seat: usize) {
        self.mark::<G>(HOLD, seat);
    }

    pub fn back<G: Game>(&mut self, seat: usize) {
        self.mark::<G>(BACK, seat);
    }

    /// The input `seat` is stepped with.
    pub fn input<G: Game>(&mut self, seat: usize, words: &Words) {
        let n = <G::Input as Record>::LEN;
        self.now[seat * n..][..n].copy_from_slice(&words[..n]);
    }

    /// An act done before the step.
    pub fn act<G: Game>(&mut self, seat: usize, words: &Words) {
        // (Never more than there is room for: a room does no more a step than was counted.)
        if self.acts.len() + 1 + <G::Act as Record>::LEN <= self.acts.capacity() {
            self.acts.push(seat as u32);
            self.acts.extend_from_slice(&words[..<G::Act as Record>::LEN]);
        } else {
            self.snap();
        }
    }

    /// The step is taken: its frame, and with `hash` what the game came to.
    pub fn step<G: Game>(&mut self, hash: Option<u64>) {
        let (n, a) = (<G::Input as Record>::LEN, <G::Act as Record>::LEN);
        self.frame(|w, t| {
            w.write_bits(TICK, KIND_BITS);
            for seat in (0..G::SEATS).filter(|s| t.sat[*s]) {
                record::write::<G::Input>(w, &t.now[seat * n..][..n], &t.was[seat * n..][..n]);
            }
            for act in t.acts.chunks_exact(1 + a) {
                w.write_bool(true);
                w.write_bits(act[0], seat_bits::<G>());
                record::write::<G::Act>(w, &act[1..], &[0; MAX_FIELDS]);
            }
            w.write_bool(false);
            w.write_bool(hash.is_some());
            if let Some(h) = hash {
                w.write_u32(h as u32);
                w.write_u32((h >> 32) as u32);
            }
        });
        self.acts.clear();
        for seat in (0..G::SEATS).filter(|s| self.sat[*s]) {
            self.was[seat * n..][..n].copy_from_slice(&self.now[seat * n..][..n]);
        }
    }

    /// The match is over, at this tick and this hash.
    pub fn end(&mut self, tick: u32, hash: u64) {
        self.frame(|w, _| {
            w.write_bits(END, KIND_BITS);
            w.write_u32(tick);
            w.write_u32(hash as u32);
            w.write_u32((hash >> 32) as u32);
        });
    }
}

/// How a tape that was played again stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Its room ended it, and the game came to the same hash there.
    Finished,
    /// It stops with no end: its server was killed or its game panicked, or it is still being
    /// written.
    CutShort,
    /// It says it was broken off there: its room wrote faster than anyone took away.
    Broken,
}

/// A tape played again, and the same as far as it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Played {
    /// Whole steps in it.
    pub ticks: u32,
    /// The last of them the game's hash was compared at.
    pub checked: u32,
    pub end: End,
}

/// Why a tape was not played, or not to its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// These bytes are no tape.
    NotOne,
    /// A tape of another version of the kit's.
    Version(u16),
    /// A tape of another game, or of this one as it was built some other time: its name, as the
    /// tape has it.
    OtherBuild { game: String },
    /// Something in it nothing here writes, after this many steps.
    Malformed { tick: u32 },
    /// Played again, the game's hash was another at `tick`, and was last the same at `same`.
    Differs { tick: u32, same: u32 },
}

/// The salt a tape says its match was played with, if these bytes are a tape of this version:
/// what its room committed to as it opened is made of this.
pub fn salt(bytes: &[u8]) -> Option<Salt> {
    let this = bytes.len() >= HEAD && bytes[..4] == MAGIC && bytes[4..6] == VERSION.to_le_bytes();
    this.then(|| Salt::new(std::array::from_fn(|k| bytes[22 + k])))
}

/// Plays a tape again on a new game and compares [`Game::hash`] wherever the tape has it: once
/// a second, and at its end.
pub fn replay<G: Game>(bytes: &[u8]) -> Result<Played, Refused> {
    let le = |at: usize, n: usize| bytes[at..at + n].iter().rev().fold(0u64, |v, b| v << 8 | u64::from(*b));
    if bytes.len() < 6 || bytes[..4] != MAGIC {
        return Err(Refused::NotOne);
    }
    if le(4, 2) != u64::from(VERSION) {
        return Err(Refused::Version(le(4, 2) as u16));
    }
    if bytes.len() < HEAD {
        return Err(Refused::NotOne);
    }
    let name = bytes.get(HEAD..HEAD + usize::from(bytes[HEAD - 1])).ok_or(Refused::NotOne)?;
    if le(6, 8) != rules::<G>() || name != &G::NAME.as_bytes()[..G::NAME.len().min(255)] {
        return Err(Refused::OtherBuild { game: String::from_utf8_lossy(name).into_owned() });
    }
    let mut game = G::new(le(14, 8));
    game.salted(salt(bytes).ok_or(Refused::NotOne)?);
    let mut held = vec![G::Input::default(); G::SEATS];
    let mut sat = vec![false; G::SEATS];
    let mut was = vec![[0u32; MAX_FIELDS]; G::SEATS];
    let mut events = Events::with_room_for(EVENTS_A_STEP).for_seats(G::SEATS);
    let (mut tick, mut checked) = (0u32, 0u32);
    let mut at = HEAD + name.len();
    let stops = |tick, checked, end| Ok(Played { ticks: tick, checked, end });
    let hash = |r: &mut BitReader<'_>| u64::from(r.read_u32()) | u64::from(r.read_u32()) << 32;
    while at < bytes.len() {
        let mut r = BitReader::new(&bytes[at..]);
        let kind = r.read_bits(KIND_BITS);
        // A frame that runs past the end is where the tape was cut: nothing of it counts.
        // And one is whole to its last byte, whose bits past it are written 0: anything else
        // there is damage.
        macro_rules! whole {
            () => {
                if r.overflowed() {
                    return stops(tick, checked, End::CutShort);
                }
                if r.read_bits((r.bits_read().wrapping_neg() % 8) as u32) != 0 {
                    return Err(Refused::Malformed { tick });
                }
            };
        }
        match kind {
            TICK => {
                for seat in (0..G::SEATS).filter(|s| sat[*s]) {
                    let Ok(w) = record::read::<G::Input>(&mut r, &was[seat]) else {
                        return stops(tick, checked, End::CutShort);
                    };
                    (held[seat], was[seat]) = (G::Input::from_words(&w), w);
                }
                events.clear();
                while r.read_bool() {
                    let seat = r.read_bits(seat_bits::<G>()) as usize;
                    let Ok(w) = record::read::<G::Act>(&mut r, &[0; MAX_FIELDS]) else {
                        return stops(tick, checked, End::CutShort);
                    };
                    if seat >= G::SEATS {
                        return Err(Refused::Malformed { tick });
                    }
                    game.act(seat, &G::Act::from_words(&w), &mut events);
                }
                let check = r.read_bool().then(|| hash(&mut r));
                whole!();
                game.step(&held, &mut events);
                tick += 1;
                if let Some(theirs) = check {
                    if theirs != game.hash() {
                        return Err(Refused::Differs { tick, same: checked });
                    }
                    checked = tick;
                }
            }
            JOIN | LEAVE | HOLD | BACK => {
                let seat = r.read_bits(seat_bits::<G>()) as usize;
                let bot = kind == JOIN && r.read_bool();
                whole!();
                if seat >= G::SEATS {
                    return Err(Refused::Malformed { tick });
                }
                match kind {
                    JOIN => {
                        sat[seat] = true;
                        game.join(seat, if bot { Who::Bot } else { Who::Person });
                    }
                    LEAVE => {
                        (sat[seat], held[seat]) = (false, G::Input::default());
                        game.leave(seat);
                    }
                    _ => {}
                }
            }
            END => {
                let (theirs, ended) = (r.read_u32(), hash(&mut r));
                whole!();
                if theirs != tick || at + r.bits_read() / 8 != bytes.len() {
                    return Err(Refused::Malformed { tick });
                }
                if ended != game.hash() {
                    return Err(Refused::Differs { tick, same: checked });
                }
                return stops(tick, tick, End::Finished);
            }
            // The last byte there is, as an end is: a tape says nothing after either.
            BROKEN if bytes[at..] == [BROKEN as u8] => return stops(tick, checked, End::Broken),
            _ => return Err(Refused::Malformed { tick }),
        }
        at += r.bits_read() / 8;
    }
    stops(tick, checked, End::CutShort)
}
