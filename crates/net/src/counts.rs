//! What the server counts. Nothing it drops, refuses, defers or ends goes without a number here,
//! named for its cause: `/status.json` serves them all, and a `status:` line in the log says
//! which moved ([`line`]).
//!
//! Every one is a total since the server started, in an atomic: whoever counts neither locks nor
//! allocates, and whoever reads holds nobody up. A room's own ([`RoomCounts`]) are kept twice, for
//! that room and summed over every room there has been, and are brought up to date by the room's
//! thread once a tick.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// A set of counts: each an atomic, with its name.
macro_rules! counted {
    ($(#[$m:meta])* pub struct $name:ident { $($(#[$d:meta])* $field:ident,)* }) => {
        $(#[$m])*
        #[derive(Debug, Default)]
        pub struct $name {
            $($(#[$d])* pub $field: AtomicU64,)*
        }

        impl $name {
            /// Each count's name, in the order [`each`](Self::each) gives them.
            pub const NAMES: &'static [&'static str] = &[$(stringify!($field)),*];

            /// Every count, by name, as it is now.
            pub fn each(&self, mut f: impl FnMut(&'static str, u64)) {
                $(f(stringify!($field), self.$field.load(Ordering::Relaxed));)*
            }

            /// All of them, as they are now.
            pub fn read(&self) -> Vec<(&'static str, u64)> {
                vec![$((stringify!($field), self.$field.load(Ordering::Relaxed))),*]
            }
        }
    };
}

counted! {
    /// What one room counts. (Summed over every room: [`Counts::rooms`].)
    pub struct RoomCounts {
        /// Steps taken.
        ticks,
        /// Ticks that ended past the time they were due.
        late,
        /// Ticks whose own work took longer than a tick lasts.
        overran,
        /// Datagrams the room was handed by its players' sessions, and took up.
        datagrams_in,
        /// Datagrams dropped because the room had [`INBOX`](crate::rooms::INBOX) waiting already.
        inbox_full,
        /// Datagrams that came for a seat after whoever sent them had left it.
        after_leaving,
        /// Packets that weren't ones a page of ours writes.
        malformed,
        /// Packets whose inputs all came too late to use. A bad line does this to an honest
        /// player: it is pressure, and no fault of theirs.
        inputs_late,
        /// Packets with inputs for ticks too far ahead to keep.
        inputs_ahead,
        /// Acts numbered past all a page holds unconfirmed: not kept.
        acts_out_of_window,
        /// Acts done later than their tick because their seat was past its pace. None is dropped.
        acts_deferred,
        /// Events there was no room to keep for a player, who is told how many they missed.
        events_dropped,
        /// Times a player was told they missed events.
        event_gaps,
        /// Events a game told again after a gap, past what there is room for.
        retold_dropped,
        /// Events that waited a tick for room in a datagram (once for each tick waited).
        events_held,
        /// Entities that waited a tick for room in a datagram (once for each tick waited).
        records_held,
        /// Ticks a player was sent nothing of because their line held more than it had carried:
        /// they are sent one in four until it has. A line slower than the match, for as long
        /// as it is, or one whose way down grew half a second longer at once: pressure, and
        /// nobody's fault.
        ticks_held,
        /// Matches whose tape was broken off: written faster than it was taken away to be
        /// kept. The match itself is not touched.
        tapes_broken,
        /// Datagrams the room made for its players, and their bytes.
        datagrams_out,
        bytes_out,
        /// Entities' records in them, and those of them that went whole: new to the player, or
        /// with no record they are known to have still kept to go against.
        records_out,
        records_whole,
        /// Ticks a player's own state went whole though they had been sent one before: none
        /// they are known to have was still kept.
        own_whole,
        /// Datagrams sent to a line with no room left for them in what waits to go out
        /// ([`DATAGRAM_SEND_BUFFER`](crate::endpoint::DATAGRAM_SEND_BUFFER)): the oldest waiting
        /// was dropped for each. A line slower than the match, for as long as it is.
        send_crowded,
        /// Datagrams a line would not take: too large for its path.
        send_too_large,
        /// Datagrams a line would not take: its other end takes none.
        send_refused,
        /// Players given a seat.
        seated,
        /// Players seated, or back, on a line whose other end takes smaller datagrams than the
        /// kit's largest: theirs are made that size. (One that takes less than the game can be
        /// sent in is here too, and is sent the least the game can be: what QUIC would not
        /// take of that is under `send_too_large`; what it took and the other end would not
        /// is that end's to answer, and an end built on quinn closes the line for it.)
        seated_narrow,
        /// Players who asked for a seat when the room had none left.
        found_full,
        /// Players who left: their session ended, and said so.
        left,
        /// Seats freed because their line was found gone, with no word of leaving.
        seats_swept,
        /// Seats kept for a player whose line had gone ([`Game::HOLD_SECS`]), each time one was;
        /// those taken back by their players on a new line; and those given up when nobody came
        /// back in time. (The first is the other two and the seats kept now.)
        ///
        /// [`Game::HOLD_SECS`]: netkit_sim::Game::HOLD_SECS
        seats_kept,
        seats_taken_back,
        seats_given_up,
        /// Times a seat was asked back and not given: the token was not that seat's, or the
        /// seat was no longer anyone's.
        back_refused,
    }
}

counted! {
    /// What the server counts apart from its rooms.
    pub struct ServerCounts {
        /// Connections let in to shake hands.
        connections_admitted,
        /// Connections asked to prove their address first (a QUIC Retry).
        connections_retried,
        /// Connections refused: QUIC holds all it may
        /// ([`Limits::quic_connections`](crate::admit::Limits::quic_connections)).
        refused_quic_full,
        /// Connections refused: the server has all it takes
        /// ([`Limits::connections`](crate::admit::Limits::connections)).
        refused_server_full,
        /// Connections refused: their address holds its share.
        refused_address_share,
        /// Connections refused: their address has opened its share this while.
        refused_address_pace,
        /// Handshakes that failed, that asked for a path that isn't ours, and that ran out of time:
        /// each under one of the three.
        handshakes_failed,
        handshakes_wrong_path,
        handshakes_timed_out,
        /// Lines whose handshakes were done: each says hello next.
        hellos,
        /// Lines that went before they had said hello.
        hello_never_came,
        /// Lines that did not say hello in time.
        hello_timed_out,
        /// Hellos that were not a page's: not JSON with its rules, or a room code no page sends.
        hello_bad,
        /// Hellos from a page of another version of the game.
        hello_other_rules,
        /// Joins refused: the room asked for had no seat.
        join_room_full,
        /// Joins refused: every room there may be was open, and none was theirs to sit in.
        join_server_full,
        /// Joins refused: their address has open all the rooms it may have by a code.
        join_address_share,
        /// Joins refused: their address has opened its share of rooms this while.
        join_address_pace,
        /// Joins refused: their address has as many seats kept for lines that went as it may
        /// have. (Never someone taking their own seat back.)
        join_address_seats,
        /// Joins refused at once: the room asked for was stalled, or (asking for anyone's) every
        /// room with a seat was and no more may be opened.
        join_room_stalled,
        /// Hellos that asked for a seat back and did not get it: no such room, or no such seat
        /// kept for their token (each is also the room's `back_refused`, if the room was there).
        join_seat_gone,
        /// Joins refused: the server had been asked to stop.
        join_stopping,
        /// Joins refused: the room did not answer in time.
        join_no_answer,
        /// Joins given a seat whose answer could not be written to the line in time: the seat was
        /// taken back.
        join_answer_unsent,
        /// Joins given a seat whose line had gone before they could be told (play pressed, and
        /// the page closed): the seat was taken back.
        join_line_gone,
        /// Sessions that were seated, and played.
        sessions_seated,
        /// Seated sessions that ended: the player closed the line.
        ended_by_player,
        /// Seated sessions that ended: the line went quiet until QUIC gave it up.
        ended_line_lost,
        /// Seated sessions that ended: their room had closed.
        ended_room_closed,
        /// Seated sessions that ended: the server closed the line (it was stopping, or the
        /// player had taken their seat to a new line and this was the old one).
        ended_by_server,
        /// Seated sessions that ended some other way (a protocol error).
        ended_otherwise,
        /// Datagrams that came in on seated lines.
        datagrams_heard,
        /// Datagrams dropped: their line sent more a second than a page does.
        dropped_over_rate,
        /// Datagrams dropped: larger than any a page sends.
        dropped_too_large,
        /// Rooms opened.
        rooms_opened,
        /// Rooms closed after half a minute with nobody in them.
        rooms_closed_empty,
        /// Rooms closed because the server that kept them had gone.
        rooms_closed_server_gone,
        /// Rooms that ended in a panic of the game's, or never got a thread.
        rooms_failed,
        /// Times a room was found stalled: its thread had not finished a tick in
        /// [`STALLED`](crate::rooms::STALLED). And times one was found ticking again.
        rooms_stalled,
        rooms_recovered,
        /// Rooms not opened because the operating system gave no randomness for their seed.
        no_randomness,
        /// Matches' tapes kept whole as files ([`Config::tapes`](crate::Config::tapes)), and
        /// those that were not: a file that could not be made, written or given its name, or
        /// a match's end that nothing took to its file in the second a room waits as it ends.
        tapes_kept,
        tapes_failed,
    }
}

/// Everything the server counts.
#[derive(Debug, Default)]
pub struct Counts {
    pub server: ServerCounts,
    /// Every room's counts summed, those of rooms that have closed among them.
    pub rooms: RoomCounts,
}

impl Counts {
    /// Every count by name: the server's, then the rooms' summed. No name is in both.
    pub fn each(&self, mut f: impl FnMut(&'static str, u64)) {
        self.server.each(&mut f);
        self.rooms.each(&mut f);
    }

    /// One count by its name.
    pub fn get(&self, name: &str) -> Option<u64> {
        let mut found = None;
        self.each(|n, v| {
            if n == name {
                found = Some(v);
            }
        });
        found
    }

    /// All of them, as they are now.
    pub fn read(&self) -> Vec<(&'static str, u64)> {
        [self.server.read(), self.rooms.read()].concat()
    }
}

/// One more of `count`.
pub(crate) fn up(count: &AtomicU64) {
    count.fetch_add(1, Ordering::Relaxed);
}

/// Microseconds since the first time anything here asked: a clock every thread can put in an
/// atomic and compare.
pub(crate) fn now_us() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// How the server is at one moment, for the log's line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub players: usize,
    pub rooms: usize,
    /// Rooms whose threads have stopped ticking.
    pub stalled: usize,
    pub connections: usize,
    /// The longest any room's tick took lately (µs).
    pub worst_us: u64,
    pub counts: Vec<(&'static str, u64)>,
}

/// The log's line for the time between two readings, or `None` if nothing moved in it: no count,
/// and nobody came, went or stalled. It says how things stand, then every count that moved, by
/// how much and to what.
pub fn line(was: &Reading, now: &Reading) -> Option<String> {
    use std::fmt::Write;
    let stands = |r: &Reading| (r.players, r.rooms, r.stalled, r.connections);
    let moved = now.counts.iter().zip(&was.counts).filter(|(n, w)| n.1 != w.1);
    if stands(was) == stands(now) && moved.clone().next().is_none() {
        return None;
    }
    let mut s = format!(
        "status: {} players, {} rooms ({} stalled), {} connections, worst tick {} µs;",
        now.players, now.rooms, now.stalled, now.connections, now.worst_us
    );
    for ((name, n), (_, w)) in moved {
        let _ = write!(s, " {name} +{}={n}", n.wrapping_sub(*w));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_count_has_one_name_and_is_read_by_it() {
        let c = Counts::default();
        let names: Vec<&str> = c.read().iter().map(|(n, _)| *n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "a name is the server's and the rooms' both");
        assert_eq!(names.len(), ServerCounts::NAMES.len() + RoomCounts::NAMES.len());
        assert!(c.read().iter().all(|(_, v)| *v == 0));
        up(&c.server.hello_bad);
        up(&c.rooms.inbox_full);
        up(&c.rooms.inbox_full);
        assert_eq!((c.get("hello_bad"), c.get("inbox_full"), c.get("seated")), (Some(1), Some(2), Some(0)));
        assert_eq!(c.get("no such count"), None);
    }

    #[test]
    fn the_line_is_written_only_when_something_moved_and_says_what() {
        let c = Counts::default();
        let read = |players| Reading {
            players,
            rooms: 1,
            connections: players,
            counts: c.read(),
            ..Reading::default()
        };
        let was = read(2);
        // Ten seconds in which nothing happened at all: no line.
        assert_eq!(line(&was, &read(2)), None);
        // A refusal, and ticks: said, with how many and the total; what stayed is left out.
        up(&c.server.join_room_full);
        c.rooms.ticks.fetch_add(300, Ordering::Relaxed);
        let now = read(2);
        let said = line(&was, &now).unwrap();
        assert!(said.starts_with("status: 2 players, 1 rooms (0 stalled), 2 connections"), "{said}");
        assert!(said.contains(" join_room_full +1=1") && said.contains(" ticks +300=300"), "{said}");
        assert!(!said.contains("malformed"), "{said}");
        // Someone going is something moving, though no count did.
        assert!(line(&now, &read(1)).is_some());
        assert_eq!(line(&now, &read(2)), None);
    }
}
