//! What one player has been told, and what to tell them next.
//!
//! An entity is sent when what the player sees of it changes, and once more until it is known to
//! have arrived; then it costs nothing until it changes again. It goes as a change against the
//! newest record the player confirmed, however old. What was in a datagram known lost goes again.
//! An entity out of sight is a record like any other, so it is never left behind on a page.

use netkit_sim::wire::snapshot::{
    COUNT_BITS, EVENT_BACK_BITS, EVENT_COUNT_BITS, Header, KEPT, MAX_EVENTS, ME_BACK_BITS, ME_KEPT, id_bits,
};
use netkit_sim::wire::{BitWriter, MAX_DATAGRAM, MAX_FIELDS, Words, ack, record};
use netkit_sim::{Game, Record, Slate};

use crate::Stats;

/// Datagrams remembered while their acks are awaited.
const SENT: usize = 128;
/// Datagrams a player is sent in one tick, at most.
pub const MAX_PARTS: usize = 3;
/// Events a player may have waiting.
pub const OUTBOX: usize = 256;

#[derive(Clone, Copy, Default)]
struct Sent {
    seq: u32,
    waiting: bool,
    events_end: u16,
    /// The tick of the player's own state it carried (0: none).
    me: u32,
}

/// What is sent about one entity, all but its words.
#[derive(Clone, Copy, Default)]
struct Told {
    /// Records sent, all told: the next is number `count`.
    count: u32,
    /// Which datagram carried each of the last [`KEPT`], and whether it was there (a bit each).
    seq: [u32; KEPT as usize],
    there: u8,
    /// One past the newest record confirmed (0: none), and whether the entity was there in it.
    base: u32,
    base_there: bool,
    /// The newest is known lost.
    lost: bool,
    /// The newest was sent twice.
    twice: bool,
    /// How long it has waited, by its weight.
    pressing: f32,
}

/// What the page has of an entity.
enum Has {
    /// Not what it is now.
    Old,
    /// What it is now, in one datagram not yet confirmed.
    Once,
    /// What it is now.
    All,
}

pub struct Replica<G: Game> {
    pub stream: u8,
    seq: u32,
    sent: [Sent; SENT],
    /// The entities each held, a bit each.
    held: Vec<u64>,
    /// One past the newest datagram confirmed.
    acked: u32,

    told: Vec<Told>,
    /// Each entity's last [`KEPT`] records, by number.
    ring: Vec<u32>,
    /// The confirmed one, kept however old.
    base: Vec<u32>,

    me: [(u32, Words); ME_KEPT as usize],
    me_base: u32,

    events: Vec<(u32, Words)>,
    event_first: u16,
    event_next: u16,

    queue: Vec<(f32, u16)>,
    _of: core::marker::PhantomData<G>,
}

impl<G: Game> Replica<G> {
    const LEN: usize = <G::Entity as Record>::LEN;
    const HELD: usize = G::MAX_ENTITIES.div_ceil(64);
    const ID_BITS: u32 = id_bits(G::MAX_ENTITIES);

    pub fn new() -> Self {
        const { assert!(G::MAX_ENTITIES <= 65_536, "MAX_ENTITIES is 65,536 at most") };
        Self {
            stream: 0,
            seq: 0,
            sent: [Sent::default(); SENT],
            held: vec![0; SENT * Self::HELD],
            acked: 0,
            told: vec![Told::default(); G::MAX_ENTITIES],
            ring: vec![0; G::MAX_ENTITIES * KEPT as usize * Self::LEN],
            base: vec![0; G::MAX_ENTITIES * Self::LEN],
            me: [(0, [0; MAX_FIELDS]); ME_KEPT as usize],
            me_base: 0,
            events: vec![(0, [0; MAX_FIELDS]); OUTBOX],
            event_first: 0,
            event_next: 0,
            queue: Vec::with_capacity(G::MAX_ENTITIES),
            _of: core::marker::PhantomData,
        }
    }

    /// For a new player: everything is told again, on a new stream.
    pub fn reset(&mut self) {
        self.stream = ack::next_stream(self.stream);
        (self.seq, self.acked, self.me_base) = (0, 0, 0);
        self.sent.fill(Sent::default());
        self.told.fill(Told::default());
        self.me.fill((0, [0; MAX_FIELDS]));
        (self.event_first, self.event_next) = (0, 0);
    }

    /// An event of tick `tick` for this player.
    pub fn event(&mut self, tick: u32, e: &G::Event, stats: &mut Stats) {
        if usize::from(self.event_next.wrapping_sub(self.event_first)) >= OUTBOX {
            stats.events_dropped += 1;
            return;
        }
        self.events[usize::from(self.event_next) % OUTBOX] = (tick, record::pack(e));
        self.event_next = self.event_next.wrapping_add(1);
    }

    /// What the player says they have.
    pub fn on_ack(&mut self, (stream, seq, bits): (u8, u16, u32)) {
        if stream != self.stream || self.seq == 0 {
            return;
        }
        let newest = ack::expand(seq, self.seq - 1);
        if newest >= self.seq || newest < self.acked {
            return;
        }
        for back in (0..=32).rev() {
            if (back == 0 || bits & (1 << (back - 1)) != 0)
                && let Some(s) = newest.checked_sub(back)
            {
                self.arrived(s);
            }
        }
        self.acked = newest + 1;
        // The page takes nothing older than what it has, so an older one still waiting is lost.
        for k in 0..SENT {
            if self.sent[k].waiting && self.sent[k].seq < newest {
                self.lose(k);
            }
        }
    }

    fn arrived(&mut self, seq: u32) {
        let k = seq as usize % SENT;
        let s = self.sent[k];
        if !s.waiting || s.seq != seq {
            return;
        }
        self.sent[k].waiting = false;
        self.me_base = self.me_base.max(s.me);
        if s.events_end.wrapping_sub(self.event_first) <= self.event_next.wrapping_sub(self.event_first) {
            self.event_first = s.events_end;
        }
        for i in ids(&self.held[k * Self::HELD..][..Self::HELD]) {
            let t = &mut self.told[i];
            for n in t.count.saturating_sub(KEPT)..t.count {
                if t.seq[(n % KEPT) as usize] == seq && n + 1 > t.base {
                    t.base = n + 1;
                    t.base_there = t.there & (1 << (n % KEPT)) != 0;
                    let from = (i * KEPT as usize + (n % KEPT) as usize) * Self::LEN;
                    self.base[i * Self::LEN..][..Self::LEN].copy_from_slice(&self.ring[from..][..Self::LEN]);
                }
            }
        }
    }

    /// Datagram `k` of the ring never arrived (or it's as good as lost): what nothing newer has
    /// said goes again.
    fn lose(&mut self, k: usize) {
        self.sent[k].waiting = false;
        let seq = self.sent[k].seq;
        for i in ids(&self.held[k * Self::HELD..][..Self::HELD]) {
            let t = &mut self.told[i];
            if t.count > 0 && t.seq[((t.count - 1) % KEPT) as usize] == seq {
                t.lost = true;
            }
        }
    }

    /// What the page has of entity `i`, which is now `now` (or not there).
    fn has(&self, i: usize, now: Option<&[u32]>) -> Has {
        let t = &self.told[i];
        if t.count == 0 {
            return if now.is_none() { Has::All } else { Has::Old };
        }
        let last = (t.count - 1) % KEPT;
        let there = t.there & (1 << last) != 0;
        let same = match now {
            Some(w) => {
                there && *w == self.ring[(i * KEPT as usize + last as usize) * Self::LEN..][..Self::LEN]
            }
            None => !there,
        };
        match () {
            () if !same => Has::Old,
            () if t.base == t.count => Has::All,
            () if t.lost => Has::Old,
            () if t.twice => Has::All,
            () => Has::Once,
        }
    }

    /// The confirmed record a change of entity `i` may go against: one the page still keeps.
    fn against(&self, i: usize) -> Option<u32> {
        let t = &self.told[i];
        (t.base_there && t.count - t.base < KEPT).then(|| t.base - 1)
    }

    /// This tick's datagrams, each handed to `emit`.
    pub fn send(
        &mut self,
        mut head: Header,
        me: &G::Me,
        slate: &Slate,
        stats: &mut Stats,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        let now = head.tick;
        self.queue.clear();
        for i in 0..G::MAX_ENTITIES {
            let seen = slate.get(i);
            match self.has(i, seen.map(|s| s.0)) {
                Has::All => self.told[i].pressing = 0.0,
                has => {
                    // One that left goes before one that moved: it is a few bits, and a ghost is worse.
                    let weight = seen.map_or(1e3, |s| s.1) * if matches!(has, Has::Once) { 0.5 } else { 1.0 };
                    self.told[i].pressing += weight;
                    self.queue.push((self.told[i].pressing, i as u16));
                }
            }
        }
        self.queue.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));

        let mut next = 0;
        for part in 0..MAX_PARTS {
            if part > 0 && next >= self.queue.len() {
                break;
            }
            let k = self.seq as usize % SENT;
            if self.sent[k].waiting {
                self.lose(k); // no word of it in all that time
            }
            let mut buf = [0u8; MAX_DATAGRAM];
            let mut w = BitWriter::new(&mut buf);
            head.seq = self.seq as u16;
            head.stream = self.stream;
            head.has_me = part == 0;
            head.write(&mut w);
            let mut events_end = self.event_first;
            if part == 0 {
                self.write_me(&mut w, now, me);
                events_end = self.write_events(&mut w, now);
            }
            self.held[k * Self::HELD..][..Self::HELD].fill(0);
            while let Some(&(_, i)) = self.queue.get(next) {
                let i = usize::from(i);
                if !self.write_entity(&mut w, i, slate.get(i).map(|s| s.0)) {
                    break;
                }
                self.held[k * Self::HELD + i / 64] |= 1 << (i % 64);
                stats.records += 1;
                next += 1;
            }
            w.write_bool(false);
            debug_assert!(!w.overflowed());
            let n = w.bytes_written();
            self.sent[k] =
                Sent { seq: self.seq, waiting: true, events_end, me: if part == 0 { now } else { 0 } };
            self.seq += 1;
            stats.datagrams += 1;
            stats.bytes += n as u64;
            emit(&buf[..n]);
        }
    }

    fn write_me(&mut self, w: &mut BitWriter<'_>, now: u32, me: &G::Me) {
        let cur = record::pack(me);
        let base = self.me[(self.me_base % ME_KEPT) as usize];
        let back = now - self.me_base;
        let good = self.me_base != 0 && base.0 == self.me_base && back < ME_KEPT;
        w.write_bool(good);
        if good {
            w.write_bits(back, ME_BACK_BITS);
            record::write::<G::Me>(w, &cur, &base.1);
        } else {
            record::write::<G::Me>(w, &cur, &[0; MAX_FIELDS]);
        }
        self.me[(now % ME_KEPT) as usize] = (now, cur);
    }

    /// The oldest waiting events, in at most half of what is left. Returns one past the last.
    fn write_events(&mut self, w: &mut BitWriter<'_>, now: u32) -> u16 {
        let waiting = usize::from(self.event_next.wrapping_sub(self.event_first)).min(MAX_EVENTS);
        let at = |k: usize| usize::from(self.event_first.wrapping_add(k as u16)) % OUTBOX;
        let mut room = w.bits_remaining() / 2;
        let mut n = 0;
        while n < waiting {
            let bits =
                EVENT_BACK_BITS as usize + record::bits::<G::Event>(&self.events[at(n)].1, &[0; MAX_FIELDS]);
            if bits > room {
                break;
            }
            room -= bits;
            n += 1;
        }
        w.write_bits(n as u32, EVENT_COUNT_BITS);
        if n > 0 {
            w.write_u16(self.event_first);
        }
        for k in 0..n {
            let (tick, words) = &self.events[at(k)];
            w.write_bits((now - tick).min((1 << EVENT_BACK_BITS) - 1), EVENT_BACK_BITS);
            record::write::<G::Event>(w, words, &[0; MAX_FIELDS]);
        }
        self.event_first.wrapping_add(n as u16)
    }

    /// Writes entity `i`, if it fits.
    fn write_entity(&mut self, w: &mut BitWriter<'_>, i: usize, now: Option<&[u32]>) -> bool {
        let base = self.against(i);
        let repeat = matches!(self.has(i, now), Has::Once);
        let zero = [0; MAX_FIELDS];
        let from = match base {
            Some(_) => &self.base[i * Self::LEN..][..Self::LEN],
            None => &zero[..Self::LEN],
        };
        let body = now.map_or(0, |cur| {
            1 + if base.is_some() { COUNT_BITS as usize } else { 0 } + record::bits::<G::Entity>(cur, from)
        });
        // Another entity's bit, its number, its record's number, whether it's there; and the bit
        // that ends the list.
        if w.bits_remaining() < (1 + Self::ID_BITS + COUNT_BITS + 1) as usize + body + 1 {
            return false;
        }
        let t = &mut self.told[i];
        w.write_bool(true);
        w.write_bits(i as u32, Self::ID_BITS);
        w.write_bits(t.count % (1 << COUNT_BITS), COUNT_BITS);
        w.write_bool(now.is_some());
        let slot = t.count % KEPT;
        if let Some(cur) = now {
            w.write_bool(base.is_some());
            if let Some(n) = base {
                w.write_bits(n % (1 << COUNT_BITS), COUNT_BITS);
            }
            record::write::<G::Entity>(w, cur, from);
            self.ring[(i * KEPT as usize + slot as usize) * Self::LEN..][..Self::LEN].copy_from_slice(cur);
            t.there |= 1 << slot;
        } else {
            t.there &= !(1 << slot);
        }
        t.twice = repeat;
        t.seq[slot as usize] = self.seq;
        t.count += 1;
        t.lost = false;
        t.pressing = 0.0;
        true
    }
}

impl<G: Game> Default for Replica<G> {
    fn default() -> Self {
        Self::new()
    }
}

/// Every bit set, by number.
fn ids(words: &[u64]) -> impl Iterator<Item = usize> + '_ {
    words.iter().enumerate().flat_map(|(w, &word)| {
        let mut bits = word;
        core::iter::from_fn(move || {
            (bits != 0).then(|| {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                w * 64 + b
            })
        })
    })
}
