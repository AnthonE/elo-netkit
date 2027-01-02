//! What one player has been told, and what to tell them next.
//!
//! An entity is sent when what the player sees of it changes, and once more until it is known to
//! have arrived; then it costs nothing until it changes again. It goes as a change against the
//! newest record the player confirmed that both sides still keep: the newest few, and older ones
//! further and further apart (`snapshot::KEPT`), so an ack that is late finds its record kept.
//! What was in a datagram known lost goes again.
//! An entity out of sight is a record like any other, so it is never left behind on a page.
//!
//! An event is numbered and kept until it is known to have arrived. The ones not yet sent, or in
//! a datagram known lost, go first, so new ones go out while old ones are still on their way.
//! What room for events is left after them carries the oldest still on their way again, every
//! tick: on a quiet line a lost or overtaken datagram costs an event a tick, not a round trip.
//! When more wait than there is room to keep, the ones that don't fit are counted, and the count
//! is sent in their place: a player is told what they missed, never cut.
//!
//! A line that carries less than it is sent keeps the rest waiting somewhere along it, and the
//! player sees the match as late as that wait is long. Only the acks show it: each confirms a
//! datagram sent longer ago than the line's own round trip, by more than its packet was longer
//! on its way up. Such a player is
//! [`behind`](Replica::behind), and the room sends them fewer ticks until the wait has gone.
//! (No rate is worked out and nothing is paced: a line's bytes a second are not the room's to
//! guess.)

use netkit_sim::wire::snapshot::{
    EVENT_BACK_BITS, EVENT_COUNT_BITS, EVENT_GAP_BITS, EVENT_WINDOW, Header, KEPT, MAX_EVENTS, ME_BACK_BITS,
    ME_KEPT, PLACE_BITS, Place, SLOT_BITS, id_bits, kept_number,
};
use netkit_sim::wire::{BitWriter, MAX_DATAGRAM, MAX_FIELDS, Words, ack, fields, record};
use netkit_sim::{Game, Record, Slate};

use crate::Stats;

/// Datagrams remembered while their acks are awaited: all a player may be sent in as many ticks
/// as an entity's records reach back (`snapshot::KEPT`), so an ack that late still finds its
/// datagram, at three a tick as at one. (A bit an entity number for each: 48 bytes a player for
/// every number, where 128 datagrams took 16, beside the few hundred its records take.)
const SENT: usize = MAX_PARTS * 128;
/// Datagrams a player is sent in one tick, at most.
pub const MAX_PARTS: usize = 3;
/// Events a player may have waiting: sent and not yet known to have arrived, or not yet sent. As
/// many as one step may tell, so a step alone never overflows a player who has kept up.
pub const OUTBOX: usize = EVENT_WINDOW;
/// Room there must be again before a player is told of a gap: for the word of it, and for what
/// the game then tells again ([`Game::retell`]).
pub const GAP_ROOM: usize = 64;
/// Events the game may tell again after a gap ([`Game::retell`]): all that fit with the word of it.
pub const RETOLD: usize = OUTBOX - 1;
/// A player is behind when a datagram is confirmed this much later (µs) than the quickest on
/// their line was: more than a line's own unevenness, and over its own round trip, so a far
/// line is no more behind than a near one. No longer once one is not.
const BEHIND_US: u64 = 500_000;

#[derive(Clone, Copy, Default)]
struct Sent {
    seq: u32,
    waiting: bool,
    /// The events it carried for the first time (or the first since one was lost) are among these
    /// numbers: the first, and one past the last.
    events: (u16, u16),
    /// It also carried every event of these numbers that had not arrived when it was sent.
    again: (u16, u16),
    /// The tick of the player's own state it carried (0: none).
    me: u32,
    /// When it was sent (µs).
    at: u64,
}

/// What is sent about one entity, all but its words.
#[derive(Clone, Copy, Default)]
struct Told {
    /// Records sent, all told: the next is number `count`.
    count: u32,
    /// Which datagram carried the record kept in each slot; and a bit a slot: whether it has a
    /// record, whether the entity was there in it, and whether it is confirmed.
    seq: [u32; KEPT as usize],
    held: u8,
    there: u8,
    got: u8,
    /// One past the newest record confirmed (0: none).
    base: u32,
    /// The newest is known lost.
    lost: bool,
    /// The newest was sent twice.
    twice: bool,
    /// How long it has waited, by its weight.
    pressing: f32,
}

/// Where an event waiting for a player is.
#[derive(Clone, Copy, Default, PartialEq)]
enum Post {
    /// Not sent, or in a datagram known lost: it goes in the next there is room in.
    #[default]
    Owed,
    /// In a datagram not yet heard of.
    Flying,
    /// Arrived.
    Got,
}

/// One event waiting for a player, all but its words.
#[derive(Clone, Copy, Default)]
struct Waiting {
    tick: u32,
    /// Not an event but a gap where this many were never kept (0: an event).
    gap: u32,
    /// The datagram that carried it when it was last owed. (Those that carried it again since
    /// remember it themselves: [`Sent::again`].)
    seq: u32,
    post: Post,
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
    /// The most bytes in a datagram of theirs ([`limit`](Self::limit)).
    limit: usize,
    /// The least time from a datagram's sending to word that it arrived (µs): the line's round
    /// trip, with nothing waiting on it.
    trip: u64,
    /// The least the room's clock has been ahead of the page's when a packet of theirs came
    /// (ms, wrapping): how far one is over it is how much longer its way up was.
    up: Option<u16>,
    /// The last confirmed took that much longer than it; and the player is behind.
    late: bool,
    behind: bool,

    told: Vec<Told>,
    /// The entities the page has, or is being told it no longer has: a bit each. Every other
    /// one it has nothing of, and until it is seen there is nothing to ask about it.
    open: Vec<u64>,
    /// Each entity's [`KEPT`] records, by slot.
    ring: Vec<u32>,

    me: [(u32, Words); ME_KEPT as usize],
    me_base: u32,

    /// The events waiting, by number, and each one's words.
    events: Vec<Waiting>,
    event_words: Vec<u32>,
    /// The oldest not known to have arrived, and the next one's number.
    event_first: u16,
    event_next: u16,
    /// Events there was no room to keep since the player was last told of a gap.
    missed: u32,
    /// Room the gap's word and what the game told again wanted, the last time they didn't fit.
    gap_room: usize,

    queue: Vec<(f32, u16)>,
    _of: core::marker::PhantomData<G>,
}

impl<G: Game> Replica<G> {
    const LEN: usize = <G::Entity as Record>::LEN;
    const EVENT_LEN: usize = <G::Event as Record>::LEN;
    const HELD: usize = G::MAX_ENTITIES.div_ceil(64);
    const ID_BITS: u32 = id_bits(G::MAX_ENTITIES);
    /// The smallest datagram a player of this game can be sent the match in, in bytes: room for
    /// their own state whole and the largest event there can be, in half of what is left after
    /// it as events are given; or for the largest entity there can be, alone. (The kit's own
    /// toy: 44. A game of the largest records there can be: 483.)
    pub const LEAST: usize = {
        let event = fields::most(<G::Event as Record>::WIDTHS);
        let event = if event > EVENT_GAP_BITS as usize { event } else { EVENT_GAP_BITS as usize };
        let run = (2 * EVENT_COUNT_BITS + 16 + EVENT_BACK_BITS + 1) as usize + event;
        let own = Header::BITS
            + (1 + ME_BACK_BITS) as usize
            + fields::most(<G::Me as Record>::WIDTHS)
            + 2 * run
            + 1;
        let entity = (1 + Self::ID_BITS + PLACE_BITS + 1 + 1 + SLOT_BITS) as usize;
        let thing = Header::BITS + entity + fields::most(<G::Entity as Record>::WIDTHS) + 1;
        (if own > thing { own } else { thing }).div_ceil(8)
    };

    pub fn new() -> Self {
        const { assert!(G::MAX_ENTITIES <= 65_536, "MAX_ENTITIES is 65,536 at most") };
        Self {
            stream: 0,
            seq: 0,
            sent: [Sent::default(); SENT],
            held: vec![0; SENT * Self::HELD],
            acked: 0,
            limit: MAX_DATAGRAM,
            trip: u64::MAX,
            up: None,
            late: false,
            behind: false,
            told: vec![Told::default(); G::MAX_ENTITIES],
            open: vec![0; Self::HELD],
            ring: vec![0; G::MAX_ENTITIES * KEPT as usize * Self::LEN],
            me: [(0, [0; MAX_FIELDS]); ME_KEPT as usize],
            me_base: 0,
            events: vec![Waiting::default(); OUTBOX],
            event_words: vec![0; OUTBOX * Self::EVENT_LEN],
            event_first: 0,
            event_next: 0,
            missed: 0,
            gap_room: GAP_ROOM,
            queue: Vec::with_capacity(G::MAX_ENTITIES),
            _of: core::marker::PhantomData,
        }
    }

    /// For a new player: everything is told again, on a new stream.
    pub fn reset(&mut self) {
        self.stream = ack::next_stream(self.stream);
        (self.seq, self.acked, self.me_base, self.limit) = (0, 0, 0, MAX_DATAGRAM);
        (self.trip, self.up, self.late, self.behind) = (u64::MAX, None, false, false);
        self.sent.fill(Sent::default());
        self.told.fill(Told::default());
        self.open.fill(0);
        self.me.fill((0, [0; MAX_FIELDS]));
        (self.event_first, self.event_next, self.missed, self.gap_room) = (0, 0, 0, GAP_ROOM);
    }

    /// The player's line carries datagrams of `bytes` at most: theirs are made no larger, if that
    /// is smaller than the kit's own ([`MAX_DATAGRAM`]). Never smaller than the game can be sent
    /// in ([`LEAST`](Self::LEAST)): false for a line that takes less, whose datagrams are then
    /// that size, and are the line's to refuse, or its other end's to take badly: nothing here
    /// keeps them from it. (Until the next [`reset`](Self::reset).)
    pub fn limit(&mut self, bytes: usize) -> bool {
        self.limit = bytes.clamp(Self::LEAST.min(MAX_DATAGRAM), MAX_DATAGRAM);
        bytes >= Self::LEAST
    }

    /// What this player is not known to have heard, as their line is given up for a new one:
    /// the events waiting that are not known to have arrived, and then what is already counted
    /// as missed (a count not yet told, or told in a word of a gap that never arrived). The
    /// first is not yet in any count of the dropped; the second is.
    pub fn unheard(&self) -> (u32, u32) {
        let (mut events, mut counted) = (0u32, self.missed);
        let mut n = self.event_first;
        while n != self.event_next {
            let e = &self.events[usize::from(n) % OUTBOX];
            if e.post != Post::Got {
                if e.gap > 0 {
                    counted = counted.saturating_add(e.gap);
                } else {
                    events += 1;
                }
            }
            n = n.wrapping_add(1);
        }
        (events, counted)
    }

    /// `n` events already counted as dropped are owed to the player again as a gap: the word
    /// of them went on a line that has gone.
    pub fn owe(&mut self, n: u32) {
        self.missed = self.missed.saturating_add(n);
    }

    /// Events waiting.
    pub fn waiting(&self) -> usize {
        usize::from(self.event_next.wrapping_sub(self.event_first))
    }

    /// An event of tick `tick` for this player. When there is no room it is counted, and so is
    /// every one after it until the player has been told of the gap ([`gap`](Self::gap)): what
    /// they hear stays in order, with the count where the missing ones were.
    pub fn event(&mut self, tick: u32, e: &G::Event, stats: &mut Stats) {
        if self.missed > 0 || self.waiting() >= OUTBOX {
            self.miss(1, stats);
            return;
        }
        self.keep(tick, 0, &record::pack(e));
    }

    /// `n` events for this player were never kept.
    pub fn miss(&mut self, n: u32, stats: &mut Stats) {
        self.missed = self.missed.saturating_add(n);
        stats.events_dropped += u64::from(n);
    }

    /// Whether the player is owed word of a gap, and there may be room again to give it.
    pub fn gap_due(&self) -> bool {
        self.missed > 0 && OUTBOX - self.waiting() >= self.gap_room
    }

    /// Puts word of the gap among the events, where what was missed would have been: once for the
    /// gap, and it arrives as an event does. Only if there is room for it and for the `retold`
    /// events the game has to tell again after it: otherwise nothing is put, and the gap is due
    /// when there is that much room. So what is told again never overflows into a gap of its own.
    pub fn gap(&mut self, tick: u32, retold: usize, stats: &mut Stats) -> bool {
        let room = (1 + retold).max(GAP_ROOM);
        if OUTBOX - self.waiting() < room {
            self.gap_room = room;
            return false;
        }
        self.keep(tick, self.missed, &[0; MAX_FIELDS]);
        (self.missed, self.gap_room) = (0, GAP_ROOM);
        stats.event_gaps += 1;
        true
    }

    /// An event the game tells again after a gap: [`gap`](Self::gap) saw that there is room.
    pub fn retold(&mut self, tick: u32, e: &G::Event) {
        debug_assert!(self.missed == 0 && self.waiting() < OUTBOX);
        self.keep(tick, 0, &record::pack(e));
    }

    fn keep(&mut self, tick: u32, gap: u32, words: &Words) {
        let k = usize::from(self.event_next) % OUTBOX;
        self.events[k] = Waiting { tick, gap, seq: 0, post: Post::Owed };
        self.event_words[k * Self::EVENT_LEN..][..Self::EVENT_LEN].copy_from_slice(&words[..Self::EVENT_LEN]);
        self.event_next = self.event_next.wrapping_add(1);
    }

    /// The events datagram `seq` carried, among the numbers `from` to `to`, are now at `post`.
    fn posted(&mut self, (from, to): (u16, u16), seq: u32, post: Post) {
        let mut n = from;
        while n != to {
            // (One the player has had since is no longer among those waiting.)
            if n.wrapping_sub(self.event_first) < self.event_next.wrapping_sub(self.event_first) {
                let e = &mut self.events[usize::from(n) % OUTBOX];
                if e.post == Post::Flying && e.seq == seq {
                    e.post = post;
                }
            }
            n = n.wrapping_add(1);
        }
    }

    /// Whether more waits on this player's line than it has carried: what they were sent is
    /// confirmed later than the line alone would make it. Only an ack says so, and only the
    /// next unsays it: a line or a page that says nothing for a while (a tunnel, a fade, a tab
    /// the browser froze) is not behind for that, since silence is no queue, and is sent all
    /// it was; nor is one whose way up is slow, long or full, where nothing of the room's waits.
    /// (A way down that grew half a second longer at once reads the same as a queue from here,
    /// and is sent less for as long as it is so, to the end of the match if it is: the least
    /// round trip is never learned again.)
    pub fn behind(&self) -> bool {
        self.behind
    }

    /// What the player says they have, in a packet their page stamped `time_ms` by its own
    /// clock and the room heard at `now_us`.
    pub fn on_ack(&mut self, (stream, seq, bits): (u8, u16, u32), time_ms: u16, now_us: u64) {
        if stream != self.stream || self.seq == 0 {
            return;
        }
        // How much longer this packet was on its way up than the quickest: that much of its
        // ack's lateness is the way up's, where nothing the room sends waits. (A page whose
        // clock loses time reads as a way up growing longer, and is only held back the later.)
        let ahead = ((now_us / 1000) as u16).wrapping_sub(time_ms);
        let least = self.up.map_or(ahead, |l| if (ahead.wrapping_sub(l) as i16) < 0 { ahead } else { l });
        self.up = Some(least);
        let up_us = u64::from(ahead.wrapping_sub(least)) * 1000;
        let newest = ack::expand(seq, self.seq - 1);
        if newest >= self.seq || newest < self.acked {
            return;
        }
        // The newest they have, confirmed for the first time: how long that took, against the
        // quickest it has been. (A page acks at its next frame, and the room hears at its next
        // tick: both are in the quickest too.)
        let sent = self.sent[newest as usize % SENT];
        if sent.waiting && sent.seq == newest {
            let took = now_us.saturating_sub(sent.at).saturating_sub(up_us);
            self.trip = self.trip.min(took);
            // One so late may be the word of an old one, said into a gap on the way up and
            // again after it: two running is a wait.
            let over = took - self.trip;
            (self.behind, self.late) = (over > BEHIND_US && (self.behind || self.late), over > BEHIND_US);
        }
        // Those not spoken for by an earlier ack, and still remembered: each has arrived if they
        // say so, and is otherwise lost if it still waits, since the page takes nothing older
        // than what it has. (One whose place a later one has taken was lost when it was taken.)
        for seq in self.acked.max(newest.saturating_sub(SENT as u32 - 1))..=newest {
            let back = newest - seq;
            if back == 0 || back <= 32 && bits & (1 << (back - 1)) != 0 {
                self.arrived(seq);
            } else {
                let k = seq as usize % SENT;
                if self.sent[k].waiting && self.sent[k].seq == seq {
                    self.lose(k);
                }
            }
        }
        self.acked = newest + 1;
        debug_assert!(!self.sent.iter().any(|s| s.waiting && s.seq < newest));
    }

    fn arrived(&mut self, seq: u32) {
        let k = seq as usize % SENT;
        let s = self.sent[k];
        if !s.waiting || s.seq != seq {
            return;
        }
        self.sent[k].waiting = false;
        self.me_base = self.me_base.max(s.me);
        // The page keeps whatever it is sent until the ones before have come, so these have
        // arrived; there is room again for as many as have arrived with none missing before them.
        self.posted(s.events, seq, Post::Got);
        // And so has every one it carried again, whatever became of the datagram it was owed in.
        let (mut n, to) = s.again;
        while n != to {
            if n.wrapping_sub(self.event_first) < self.event_next.wrapping_sub(self.event_first) {
                let e = &mut self.events[usize::from(n) % OUTBOX];
                // (Not one told since under a number that has come round.)
                if e.tick <= s.me {
                    e.post = Post::Got;
                }
            }
            n = n.wrapping_add(1);
        }
        while self.event_first != self.event_next
            && self.events[usize::from(self.event_first) % OUTBOX].post == Post::Got
        {
            self.event_first = self.event_first.wrapping_add(1);
        }
        for i in ids(&self.held[k * Self::HELD..][..Self::HELD]) {
            let t = &mut self.told[i];
            // The record of it that datagram carried, wherever it is still kept. (One no longer
            // kept anywhere is confirmed too late to be gone against; the next kept one is not.)
            for slot in 0..KEPT as usize {
                if t.held & (1 << slot) != 0 && t.seq[slot] == seq {
                    t.got |= 1 << slot;
                    t.base = t.base.max(kept_number(t.count, slot).map_or(0, |n| n + 1));
                }
            }
        }
    }

    /// Datagram `k` of the ring never arrived (or it's as good as lost): what nothing newer has
    /// said goes again.
    fn lose(&mut self, k: usize) {
        self.sent[k].waiting = false;
        let seq = self.sent[k].seq;
        self.posted(self.sent[k].events, seq, Post::Owed);
        for i in ids(&self.held[k * Self::HELD..][..Self::HELD]) {
            let t = &mut self.told[i];
            if t.count > 0 && t.seq[Self::newest(t.count)] == seq {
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
        let last = Self::newest(t.count);
        let there = t.there & (1 << last) != 0;
        let same = match now {
            Some(w) => there && *w == self.ring[(i * KEPT as usize + last) * Self::LEN..][..Self::LEN],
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

    /// The slot of the newest of `count` records: every record is put on the lowest level.
    fn newest(count: u32) -> usize {
        ((count - 1) % 2) as usize
    }

    /// The slot of the record a change of entity `i` may go against: the newest confirmed one
    /// still kept, if the entity was there in it. The page keeps it in the same slot: it took
    /// that record, and nothing sent since is kept there, or it would be here too.
    fn against(&self, i: usize) -> Option<usize> {
        let t = &self.told[i];
        // (Of two with nothing to tell them apart, the later slot.)
        let (mut slot, mut best, mut got) = (None, 0, t.got);
        while got != 0 {
            let k = got.trailing_zeros() as usize;
            got &= got - 1;
            let n = kept_number(t.count, k).map_or(0, |n| n + 1);
            if n >= best {
                (slot, best) = (Some(k), n);
            }
        }
        let slot = slot?;
        (t.there & (1 << slot) != 0).then_some(slot)
    }

    /// This tick's datagrams, each handed to `emit`, at `now_us`.
    pub fn send(
        &mut self,
        mut head: Header,
        now_us: u64,
        me: &G::Me,
        slate: &Slate<G::Entity>,
        stats: &mut Stats,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        let now = head.tick;
        self.queue.clear();
        // What the player sees now, and what the page has of things they no longer do: nothing
        // is asked of the numbers that are neither, however many the game may use.
        for &i in slate.ids() {
            self.weigh(i as usize, slate.get(i as usize));
        }
        for w in 0..self.open.len() {
            let mut bits = self.open[w];
            while bits != 0 {
                let i = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if slate.get(i).is_none() {
                    self.weigh(i, None);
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
            let mut w = BitWriter::new(&mut buf[..self.limit]);
            head.seq = self.seq as u16;
            head.stream = self.stream;
            head.has_me = part == 0;
            head.write(&mut w);
            let mut events = (self.event_first, self.event_first);
            let mut again = events;
            if part == 0 {
                self.write_me(&mut w, now, me, stats);
                (events, again) = self.write_events(&mut w, now, self.queue.is_empty(), stats);
            }
            self.held[k * Self::HELD..][..Self::HELD].fill(0);
            while let Some(&(_, i)) = self.queue.get(next) {
                let i = usize::from(i);
                if !self.write_entity(&mut w, i, slate.get(i).map(|s| s.0), stats) {
                    break;
                }
                self.held[k * Self::HELD + i / 64] |= 1 << (i % 64);
                stats.records += 1;
                next += 1;
            }
            w.write_bool(false);
            debug_assert!(!w.overflowed());
            let n = w.bytes_written();
            let me = if part == 0 { now } else { 0 };
            self.sent[k] = Sent { seq: self.seq, waiting: true, events, again, me, at: now_us };
            self.seq += 1;
            stats.datagrams += 1;
            stats.bytes += n as u64;
            emit(&buf[..n]);
        }
        // What had no room this tick goes in the next, by its weight: said, not silent.
        stats.records_held += (self.queue.len() - next) as u64;
    }

    /// Entity `i`, seen now as `seen` (its words and weight) or not at all: whether it has
    /// something to say this tick, and how much it presses.
    fn weigh(&mut self, i: usize, seen: Option<(&[u32], f32)>) {
        match self.has(i, seen.map(|s| s.0)) {
            Has::All => {
                self.told[i].pressing = 0.0;
                // Gone, and known to be: there is nothing more to ask until it is seen again.
                // (Said twice is not known: both may be lost, and then it is said again.)
                if seen.is_none() && self.told[i].base == self.told[i].count {
                    self.open[i / 64] &= !(1 << (i % 64));
                }
            }
            has => {
                // One that left goes before one that moved: it is a few bits, and a ghost is worse.
                let weight = seen.map_or(1e3, |s| s.1) * if matches!(has, Has::Once) { 0.5 } else { 1.0 };
                self.told[i].pressing += weight;
                self.queue.push((self.told[i].pressing, i as u16));
            }
        }
    }

    fn write_me(&mut self, w: &mut BitWriter<'_>, now: u32, me: &G::Me, stats: &mut Stats) {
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
            stats.own_whole += u64::from(self.seq > 0);
        }
        self.me[(now % ME_KEPT) as usize] = (now, cur);
    }

    /// The events owed, oldest first, in runs: in half of what is left, or all of it when nothing
    /// else waits (`alone`). What is new is never held up behind one already on its way; then, in
    /// the room left, the oldest still on their way go again, so a datagram lost or overtaken
    /// costs them a tick and not a round trip. Returns the numbers the owed ones are among, and
    /// the numbers of which every one not yet arrived is in this datagram.
    fn write_events(
        &mut self,
        w: &mut BitWriter<'_>,
        now: u32,
        alone: bool,
        stats: &mut Stats,
    ) -> ((u16, u16), (u16, u16)) {
        let first = self.event_first;
        let waiting = self.waiting();
        let at = |k: usize| usize::from(first.wrapping_add(k as u16)) % OUTBOX;
        // Less the empty run that ends them, and the bit that ends the entities.
        let room = if alone { w.bits_remaining().saturating_sub(1) } else { w.bits_remaining() / 2 };
        let mut room = room.saturating_sub(EVENT_COUNT_BITS as usize);
        let (mut from, mut to) = (None, first);
        let mut k = 0;
        while k < waiting {
            if self.events[at(k)].post != Post::Owed {
                k += 1;
                continue;
            }
            // A run: as many as are owed from here on, and fit.
            let (mut n, mut bits) = (0, (EVENT_COUNT_BITS + 16) as usize);
            while k + n < waiting && n < MAX_EVENTS {
                let e = self.events[at(k + n)];
                if e.post != Post::Owed {
                    break;
                }
                let body = self.event_bits(at(k + n));
                if bits + EVENT_BACK_BITS as usize + 1 + body > room {
                    break;
                }
                bits += EVENT_BACK_BITS as usize + 1 + body;
                n += 1;
            }
            if n == 0 {
                break;
            }
            room -= bits;
            self.write_run(w, now, k, n);
            for j in k..k + n {
                let e = &mut self.events[at(j)];
                (e.post, e.seq) = (Post::Flying, self.seq);
            }
            from.get_or_insert(first.wrapping_add(k as u16));
            k += n;
            to = first.wrapping_add(k as u16);
        }
        // Those still owed (all are from where the writing stopped) wait for the next tick.
        stats.events_held += (k..waiting).filter(|j| self.events[at(*j)].post == Post::Owed).count() as u64;
        // Again, from the oldest: runs of those on their way in an earlier datagram, up to the
        // first that doesn't fit or is owed still. Every one before that is in this datagram or
        // has arrived.
        let mut k = 0;
        'again: while k < waiting {
            let here = |e: &Waiting| e.post == Post::Got || e.post == Post::Flying && e.seq == self.seq;
            if here(&self.events[at(k)]) {
                k += 1;
                continue;
            }
            let (mut n, mut bits) = (0, (EVENT_COUNT_BITS + 16) as usize);
            while k + n < waiting && n < MAX_EVENTS {
                let e = self.events[at(k + n)];
                if here(&e) {
                    break;
                }
                let body = self.event_bits(at(k + n));
                if e.post == Post::Owed || bits + EVENT_BACK_BITS as usize + 1 + body > room {
                    if n > 0 {
                        self.write_run(w, now, k, n);
                    }
                    k += n;
                    break 'again;
                }
                bits += EVENT_BACK_BITS as usize + 1 + body;
                n += 1;
            }
            room -= bits;
            self.write_run(w, now, k, n);
            k += n;
        }
        w.write_bits(0, EVENT_COUNT_BITS);
        ((from.unwrap_or(to), to), (first, first.wrapping_add(k as u16)))
    }

    /// The bits of the waiting event in slot `slot`, all but when it happened.
    fn event_bits(&self, slot: usize) -> usize {
        match self.events[slot].gap {
            0 => {
                let words = &self.event_words[slot * Self::EVENT_LEN..][..Self::EVENT_LEN];
                record::bits::<G::Event>(words, &[0; MAX_FIELDS])
            }
            _ => EVENT_GAP_BITS as usize,
        }
    }

    /// A run of `n` waiting events from the `k`th: how many, the first one's number, and each.
    fn write_run(&self, w: &mut BitWriter<'_>, now: u32, k: usize, n: usize) {
        w.write_bits(n as u32, EVENT_COUNT_BITS);
        w.write_u16(self.event_first.wrapping_add(k as u16));
        for j in k..k + n {
            let slot = usize::from(self.event_first.wrapping_add(j as u16)) % OUTBOX;
            let e = &self.events[slot];
            w.write_bits((now - e.tick).min((1 << EVENT_BACK_BITS) - 1), EVENT_BACK_BITS);
            w.write_bool(e.gap > 0);
            if e.gap > 0 {
                w.write_bits(e.gap.min((1 << EVENT_GAP_BITS) - 1), EVENT_GAP_BITS);
            } else {
                let words = &self.event_words[slot * Self::EVENT_LEN..][..Self::EVENT_LEN];
                record::write::<G::Event>(w, words, &[0; MAX_FIELDS]);
            }
        }
    }

    /// Writes entity `i`, if it fits.
    fn write_entity(
        &mut self,
        w: &mut BitWriter<'_>,
        i: usize,
        now: Option<&[u32]>,
        stats: &mut Stats,
    ) -> bool {
        let base = self.against(i);
        let repeat = matches!(self.has(i, now), Has::Once);
        let mut from = [0; MAX_FIELDS];
        if let Some(slot) = base {
            let kept = &self.ring[(i * KEPT as usize + slot) * Self::LEN..][..Self::LEN];
            from[..Self::LEN].copy_from_slice(kept);
        }
        let from = &from[..Self::LEN];
        let body = now.map_or(0, |cur| {
            1 + if base.is_some() { SLOT_BITS as usize } else { 0 } + record::bits::<G::Entity>(cur, from)
        });
        // Another entity's bit, its number, its record's place, whether it's there; and the bit
        // that ends the list.
        if w.bits_remaining() < (1 + Self::ID_BITS + PLACE_BITS + 1) as usize + body + 1 {
            return false;
        }
        let t = &mut self.told[i];
        let place = Place::of(t.count);
        w.write_bool(true);
        w.write_bits(i as u32, Self::ID_BITS);
        place.write(w);
        w.write_bool(now.is_some());
        if let Some(cur) = now {
            w.write_bool(base.is_some());
            if let Some(slot) = base {
                w.write_bits(slot as u32, SLOT_BITS);
            }
            record::write::<G::Entity>(w, cur, from);
            stats.records_whole += u64::from(base.is_none());
        }
        // Kept wherever its number puts it, in place of what was there.
        for slot in place.slots() {
            if let Some(cur) = now {
                self.ring[(i * KEPT as usize + slot) * Self::LEN..][..Self::LEN].copy_from_slice(cur);
            }
            t.held |= 1 << slot;
            t.there = t.there & !(1 << slot) | u8::from(now.is_some()) << slot;
            t.got &= !(1 << slot);
            t.seq[slot] = self.seq;
        }
        self.open[i / 64] |= 1 << (i % 64);
        t.twice = repeat;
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
