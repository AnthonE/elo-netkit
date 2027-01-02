//! One player's connection: a hello on a stream, then datagrams both ways until either hangs up.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use netkit_sim::Game;
use netkit_sim::wire::MAX_DATAGRAM;
use serde_json::{Value, json};
use wtransport::error::ConnectionError;
use wtransport::{Connection, SendStream, VarInt};

use crate::counts::{ServerCounts, up};
use crate::rooms::{Full, Handle, Rooms, Sat, Seating, Tide, Token};

/// How long someone has to say hello, and how much they may say.
const HELLO: Duration = Duration::from_secs(5);
pub(crate) const HELLO_MOST: usize = 1_024;
/// Datagrams a second a page may send, and at once. Ours sends about [`Game::TICK_HZ`].
const RATE: f64 = 200.0;
const BURST: f64 = 200.0;

/// Reloading helps a player whose page is old; whoever makes the game has two builds to match.
const OTHER_RULES: &str =
    "this page and the server are different versions of the game: reload, or build both again";

/// Said to someone whose address has opened, by their codes, all the rooms one address may.
/// (Playing with anyone is never refused for it: `Rooms::find`.)
const OWN_SHARE: &str = "too many rooms were opened from your address: join one by its code, play with anyone, or try again in a minute";

const NO_ANSWER: &str = "that room is not answering: try another, or again in a minute";
/// Said to someone who asked for anyone's room when every one with a seat has stalled and no
/// more may be opened: the server is not full, and is not said to be.
const NONE_ANSWERING: &str = "no room here is answering: try again in a minute";

/// Said to whoever is playing when the server is asked to stop, and to whoever asks to after.
const STOPPING: &str = "the server is stopping";
/// How long a last word has to be written and taken, and then how long whoever it was for has to
/// hang up before they are hung up on. A page of ours hangs up as it reads it.
pub(crate) const LINGER: Duration = Duration::from_secs(1);

/// Why someone was not seated: words for a person, a code for their page to tell the reasons
/// apart by, and, where it is known, how many seconds until it is worth asking again.
struct Refused {
    why: Cow<'static, str>,
    code: &'static str,
    retry: Option<u32>,
}

impl Refused {
    fn new(why: &'static str, code: &'static str) -> Self {
        Self { why: why.into(), code, retry: None }
    }

    fn retry(self, secs: u32) -> Self {
        Self { retry: Some(secs), ..self }
    }
}

/// Said to someone who asks for a seat back that is not kept for them: they were away longer
/// than seats are kept, or the server has been started again since.
const SEAT_GONE: &str = "your seat was not kept: you were away too long";

/// Tells the room their line has ended, however this ends.
struct Seated {
    room: Handle,
    who: Seating,
    /// What takes the seat back, if seats are kept here.
    token: Option<Token>,
    /// Whether the seat is theirs no longer when the line ends: until they have been told they
    /// have it (nobody could come back for a seat they never heard of), and once they say they
    /// are leaving. Otherwise it is kept for them a while ([`Game::HOLD_SECS`]).
    for_good: bool,
}

impl Seated {
    /// Someone new to their seat: until they are [`told`](Self::told) of it, it is not kept.
    fn new(room: Handle, (who, token): Sat) -> Self {
        Self { room, who, token, for_good: true }
    }

    /// Someone back in a seat that was kept for them. If they never hear so it is kept again,
    /// not given up: they know of it, and have its token still.
    fn back(room: Handle, (who, token): Sat) -> Self {
        Self { room, who, token, for_good: false }
    }

    /// They know of their seat, and how to take it back: from here it is kept if the line goes.
    fn told(&mut self) {
        self.for_good = false;
    }

    /// They said they are leaving: the seat is not kept for someone who will not be back.
    fn leaving(&mut self) {
        self.for_good = true;
    }
}

impl Drop for Seated {
    fn drop(&mut self) {
        self.room.leave(self.who, self.for_good);
    }
}

/// One more playing, until it is dropped ([`Rooms::playing`]).
struct Playing<'a>(&'a AtomicUsize);

impl<'a> Playing<'a> {
    fn one(of: &'a AtomicUsize) -> Self {
        of.fetch_add(1, Ordering::AcqRel);
        Self(of)
    }
}

impl Drop for Playing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A player's session, from their hello to the end of their line. However it ends, the line is
/// closed here and not left to close when the last of its handles is dropped: a room asked for a
/// seat holds one too, and a room that is stuck would hold it, and the connection with it, for
/// good, outside every count (the server's own pings keep it alive).
pub async fn run<G: Game>(line: Connection, rooms: &Rooms<G>) -> anyhow::Result<()> {
    let ended = play(&line, rooms).await;
    // (Nothing to a line already closed, by them or with a reason of its own.)
    line.close(VarInt::from_u32(0), b"");
    ended
}

/// However a session ends, and whatever it is refused, is counted by its cause: each way out of
/// here adds one to a count of its own. Every hello is one of: never come, out of time, refused
/// for one reason, seated and never told, or seated; and every one seated ends one way.
async fn play<G: Game>(line: &Connection, rooms: &Rooms<G>) -> anyhow::Result<()> {
    let counts = &rooms.counts.server;
    up(&counts.hellos);
    // (A deadline for the stream and another for the words on it, as there always were.)
    let stream = tokio::time::timeout(HELLO, line.accept_bi()).await;
    let hello = match stream {
        Ok(Ok((tx, mut rx))) => {
            tokio::time::timeout(HELLO, async {
                let mut said = Vec::new();
                let mut buf = [0u8; 256];
                while !said.contains(&b'\n') && said.len() < HELLO_MOST {
                    let Some(n) = rx.read(&mut buf).await? else { break };
                    said.extend_from_slice(&buf[..n]);
                }
                anyhow::Ok((tx, rx, said))
            })
            .await
        }
        Ok(Err(e)) => Ok(Err(e.into())),
        Err(late) => Err(late),
    };
    // (Their end of the stream is kept to the session's end: let go of, it would tell them to
    // stop, and what they park on it is bounded by what it takes unread.)
    let (mut tx, mut rx, hello) = match hello {
        Ok(Ok(hello)) => hello,
        Ok(Err(e)) => {
            up(&counts.hello_never_came);
            return Err(e);
        }
        Err(late) => {
            up(&counts.hello_timed_out);
            return Err(late.into());
        }
    };
    let hello: Value = serde_json::from_slice(&hello).unwrap_or(Value::Null);
    // A room whose thread is stuck answers nobody: the seat kept for them is given back, and they
    // are told, as they would never be by waiting.
    let seated = tokio::time::timeout(HELLO, seat(&hello, line, rooms)).await.unwrap_or_else(|_| {
        up(&counts.join_no_answer);
        Err(Refused::new(NO_ANSWER, "not_answering").retry(60))
    });
    // A refusal is told in words, for the player, and by a code, for their page; and with how
    // long to wait where that is known. (A page reads all three: `web/netkit.js`.)
    let answer = match &seated {
        // With a token, the seat is kept `hold` seconds if their line goes, and the token takes
        // it back. (It is theirs alone: written to them here, and nowhere else.) And what the
        // room says of its salt, for them to hold the salt to once the room has closed.
        Ok(Seated { who, room, token: Some(token), .. }) => json!({
            "seat": who.seat, "room": room.code, "salt_commit": &*room.commit,
            "token": token.hex(), "hold": rooms.hold.as_secs_f64(),
        }),
        Ok(s) => json!({ "seat": s.who.seat, "room": s.room.code, "salt_commit": &*s.room.commit }),
        Err(Refused { why, code, retry: Some(secs) }) => json!({ "error": why, "code": code, "retry": secs }),
        Err(Refused { why, code, retry: None }) => json!({ "error": why, "code": code }),
    };
    // Their seat is taken by now, and a line that lets nothing be written to it (no credit on the
    // stream, while it answers pings) would hold it without playing: the answer goes in time, or
    // the seat goes to someone who is there. A join given a seat and never told of it is counted
    // by why it was not; one refused has its count already, whether or not they heard.
    match tokio::time::timeout(HELLO, tx.write_all(format!("{answer}\n").as_bytes())).await {
        Ok(Ok(())) => {}
        // The line went between their hello and its answer: someone who pressed play and closed
        // the page. (The seat is given back as this returns.)
        Ok(Err(e)) => {
            if seated.is_ok() {
                up(&counts.join_line_gone);
            }
            return Err(e.into());
        }
        Err(_) => {
            if seated.is_ok() {
                up(&counts.join_answer_unsent);
            }
            line.close(VarInt::from_u32(2), b"the answer to your hello could not be sent");
            anyhow::bail!("the hello's answer could not be written in {HELLO:?}");
        }
    }
    let Ok(mut seated) = seated else {
        // Give the answer time to arrive before the line goes, and them time to hang up first.
        let _ = tokio::time::timeout(HELLO, line.closed()).await;
        return Ok(());
    };
    seated.told();
    // What they say after their hello: one thing, that they are leaving. (As much is read as
    // that takes, and the rest left where it is.)
    let (mut words, mut word, mut listening) = (Vec::new(), [0u8; 64], true);

    up(&counts.sessions_seated);
    let _playing = Playing::one(&rooms.playing);
    let (mut allowed, mut last) = (BURST, Instant::now());
    // Whether the server is stopping, looked at before the first wait as after every change: one
    // seated as it began to is told like everyone else.
    let mut tide = rooms.tide.subscribe();
    // (Marked as changed: one who subscribes has seen what there is, and the first look would
    // be none, for someone seated while the server was already stopping.)
    tide.mark_changed();
    let mut known = Tide::Up;
    let ended = loop {
        // Asked whether it changed, which is a number read: looking takes the lock every
        // session shares, once for every datagram heard. (A sender gone is a change, found
        // below.)
        let now = if tide.has_changed().unwrap_or(true) { *tide.borrow_and_update() } else { known };
        if now != known {
            known = now;
            match now {
                Tide::Up => {}
                // Told on the stream their hello came on, which a page can read (the reason a
                // QUIC connection is closed with, it cannot): the match goes on for `secs`.
                Tide::Going { secs } => {
                    let word = json!({ "stopping": STOPPING, "in": secs });
                    let _ = tokio::time::timeout(LINGER, tx.write_all(format!("{word}\n").as_bytes())).await;
                }
                Tide::Gone => {
                    bye(&mut tx, line, "stopping", STOPPING).await;
                    break &counts.ended_by_server;
                }
            }
        }
        let datagram = tokio::select! {
            heard = line.receive_datagram() => match heard {
                Ok(datagram) => datagram,
                Err(why) => break ended(counts, &why),
            },
            said = rx.read(&mut word), if listening => {
                match said {
                    Ok(Some(n)) if words.len() < HELLO_MOST => words.extend_from_slice(&word[..n]),
                    _ => listening = false,
                }
                // Leaving on purpose (the page went to play elsewhere): the seat is not kept
                // for someone who said they would not be back.
                if words.windows(7).any(|w| w == b"\"leave\"") {
                    seated.leaving();
                    line.close(VarInt::from_u32(0), b"");
                    break &counts.ended_by_player;
                }
                continue;
            }
            changed = tide.changed() => {
                // (The server itself gone, with no word: the same to whoever is playing.)
                if changed.is_err() {
                    bye(&mut tx, line, "stopping", STOPPING).await;
                    break &counts.ended_by_server;
                }
                // (Waiting for a change takes it as seen: it is looked at above, as one.)
                tide.mark_changed();
                continue;
            }
        };
        up(&counts.datagrams_heard);
        let at = Instant::now();
        allowed = (allowed + (at - last).as_secs_f64() * RATE).min(BURST);
        last = at;
        // What is dropped here is dropped for one cause, and counted under it.
        if datagram.len() > MAX_DATAGRAM {
            up(&counts.dropped_too_large);
            continue;
        }
        if allowed < 1.0 {
            up(&counts.dropped_over_rate);
            continue;
        }
        allowed -= 1.0;
        if !seated.room.hear(seated.who, datagram, at) {
            bye(&mut tx, line, "closed", "the match closed").await;
            break &counts.ended_room_closed;
        }
    };
    up(ended);
    Ok(())
}

/// The last thing a player is told, and then their line is closed: `{"bye": why, "code": code}`
/// on the stream their hello came on, finished, and a moment for them to hang up first. A browser
/// shows a page nothing of why a QUIC connection was closed, so said only there, every ending
/// would read as a line that was lost; the line is closed with the same words all the same, for
/// whoever can read them.
async fn bye(tx: &mut SendStream, line: &Connection, code: &'static str, why: &'static str) {
    let word = format!("{}\n", json!({ "bye": why, "code": code }));
    let said = tokio::time::timeout(LINGER, async {
        tx.write_all(word.as_bytes()).await?;
        tx.finish().await
    });
    if matches!(said.await, Ok(Ok(()))) {
        let _ = tokio::time::timeout(LINGER, line.closed()).await;
    }
    line.close(VarInt::from_u32(1), why.as_bytes());
}

/// Which count a seated session that ended with `why` is one of.
fn ended<'a>(counts: &'a ServerCounts, why: &ConnectionError) -> &'a AtomicU64 {
    match why {
        ConnectionError::ApplicationClosed(_) | ConnectionError::ConnectionClosed(_) => {
            &counts.ended_by_player
        }
        ConnectionError::TimedOut => &counts.ended_line_lost,
        ConnectionError::LocallyClosed => &counts.ended_by_server,
        _ => &counts.ended_otherwise,
    }
}

async fn seat<G: Game>(hello: &Value, line: &Connection, rooms: &Rooms<G>) -> Result<Seated, Refused> {
    let counts = &rooms.counts.server;
    if hello["rules"].as_str() != Some(&rooms.rules()) {
        // What has no rules to compare is no page at all; one with other rules is an old page.
        let old = hello["rules"].is_string();
        up(if old { &counts.hello_other_rules } else { &counts.hello_bad });
        return Err(Refused::new(OTHER_RULES, if old { "other_rules" } else { "bad_hello" }));
    }
    let code = hello["room"].as_str().unwrap_or("").to_ascii_lowercase();
    if code.len() > 24 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        up(&counts.hello_bad);
        return Err(Refused::new("a room's code is letters, digits and dashes, 24 at most", "bad_hello"));
    }
    // Someone whose line went, back for the seat kept for them: theirs if they show its token.
    // (While the server only waits to stop, too: they are one of those it waits for.)
    if !hello["token"].is_null() {
        if *rooms.tide.borrow() == Tide::Gone {
            up(&counts.join_stopping);
            return Err(Refused::new(STOPPING, "stopping"));
        }
        let asked = hello["token"].as_str().and_then(Token::parse).zip(hello["seat"].as_u64());
        let Some((token, seat)) = asked else {
            up(&counts.hello_bad);
            return Err(Refused::new(SEAT_GONE, "bad_hello"));
        };
        let back = match rooms.get(&code) {
            Some(room) => room.back(line.clone(), seat as usize, token).await.map(|sat| (room, sat)),
            None => None,
        };
        let Some((room, sat)) = back else {
            up(&counts.join_seat_gone);
            return Err(Refused::new(SEAT_GONE, "seat_gone"));
        };
        return Ok(Seated::back(room, sat));
    }
    // A server on its way out seats nobody new, and says so: the one thing a page can do about
    // it is ask again once it is back.
    if *rooms.tide.borrow() != Tide::Up {
        up(&counts.join_stopping);
        return Err(Refused::new("the server is stopping: try again in a moment", "stopping").retry(5));
    }
    // One may fill or close between being found and being joined: look again.
    for _ in 0..3 {
        let room = rooms.find(&code, line.remote_address().ip()).map_err(|f| {
            let (count, refused) = match f {
                Full::Room => (&counts.join_room_full, Refused::new("that room is full", "room_full")),
                Full::Server => (&counts.join_server_full, Refused::new("the server is full", "server_full")),
                Full::Share => (&counts.join_address_share, Refused::new(OWN_SHARE, "address_rooms")),
                // When it may open another is known, so it is said.
                Full::Pace(secs) => (
                    &counts.join_address_pace,
                    Refused { why: own_pace(secs).into(), code: "address_rooms", retry: Some(secs) },
                ),
                // Seats kept for lines that went from their address, as many as it may have:
                // one is free within the hold, and that is said.
                Full::Kept(secs) => (
                    &counts.join_address_seats,
                    Refused { why: own_seats(secs).into(), code: "address_seats", retry: Some(secs) },
                ),
                // Said at once, as waiting for its answer would say in the end.
                Full::Stalled if code.is_empty() => {
                    (&counts.join_room_stalled, Refused::new(NONE_ANSWERING, "not_answering").retry(60))
                }
                Full::Stalled => {
                    (&counts.join_room_stalled, Refused::new(NO_ANSWER, "not_answering").retry(60))
                }
            };
            up(count);
            refused
        })?;
        if let Some((room, sat)) = room.join(line.clone()).await {
            return Ok(Seated::new(room, sat));
        }
    }
    up(&counts.join_room_full);
    Err(Refused::new("that room is full", "room_full"))
}

/// [`OWN_SHARE`], for an address that may open a room again in `secs`.
fn own_pace(secs: u32) -> String {
    format!(
        "too many rooms were opened from your address: join one by its code, play with anyone, or try \
         again in {secs} seconds"
    )
}

/// Said to someone new from an address whose lines have gone too often to be seated again yet.
fn own_seats(secs: u32) -> String {
    format!(
        "too many players from your address lost their connection just now, and their seats are being \
         kept for them: try again in {secs} seconds"
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn a_seat_is_kept_at_a_lines_end_only_for_someone_who_knows_of_it_and_did_not_say_goodbye() {
        let (room, mut left) = Handle::told_of_leaving();
        let sat = || (Handle::sitting(3), None);
        // Seated, and gone before they could be told: nobody could come back for that seat.
        drop(Seated::new(room.clone(), sat()));
        assert_eq!(left(), Some(true));
        // Told, and then their line goes: kept.
        let mut seated = Seated::new(room.clone(), sat());
        seated.told();
        drop(seated);
        assert_eq!(left(), Some(false));
        // Told, and then they say they are leaving: not kept.
        let mut seated = Seated::new(room.clone(), sat());
        seated.told();
        seated.leaving();
        drop(seated);
        assert_eq!(left(), Some(true));
        // Back for a seat kept for them, and gone again before they heard they had it: they
        // have its token still, so it is kept again, and not given up as a newcomer's is.
        drop(Seated::back(room.clone(), sat()));
        assert_eq!((left(), left()), (Some(false), None));
    }

    #[test]
    fn a_session_that_ends_is_counted_under_how_and_under_nothing_else() {
        let counts = ServerCounts::default();
        // The line went quiet until QUIC gave it up; then one the server itself closed.
        for why in [ConnectionError::TimedOut, ConnectionError::LocallyClosed, ConnectionError::TimedOut] {
            up(ended(&counts, &why));
        }
        up(ended(&counts, &ConnectionError::CidsExhausted));
        let mut got = vec![];
        counts.each(|name, n| got.push((name, n)));
        got.retain(|(_, n)| *n > 0);
        assert_eq!(got, [("ended_line_lost", 2), ("ended_by_server", 1), ("ended_otherwise", 1)]);
        assert_eq!(counts.ended_by_player.load(Ordering::Relaxed), 0);
    }
}
