//! One player's connection: a hello on a stream, then datagrams both ways until either hangs up.

use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use netkit_sim::Game;
use netkit_sim::wire::MAX_DATAGRAM;
use serde_json::{Value, json};
use wtransport::error::ConnectionError;
use wtransport::{Connection, VarInt};

use crate::counts::{ServerCounts, up};
use crate::rooms::{Full, Handle, Rooms, Seating};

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

/// Tells the room they've gone, however this ends.
struct Seated {
    room: Handle,
    who: Seating,
}

impl Drop for Seated {
    fn drop(&mut self) {
        self.room.leave(self.who);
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
    let (mut tx, _rx, hello) = match hello {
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
        Err(NO_ANSWER)
    });
    let answer = match &seated {
        Ok(s) => json!({ "seat": s.who.seat, "room": s.room.code }),
        Err(why) => json!({ "error": why }),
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
    let Ok(seated) = seated else {
        // Give the answer time to arrive before the line goes, and them time to hang up first.
        let _ = tokio::time::timeout(HELLO, line.closed()).await;
        return Ok(());
    };

    up(&counts.sessions_seated);
    let (mut allowed, mut last) = (BURST, Instant::now());
    let ended = loop {
        let datagram = match line.receive_datagram().await {
            Ok(datagram) => datagram,
            Err(why) => break ended(counts, &why),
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
            line.close(VarInt::from_u32(1), b"the match closed");
            break &counts.ended_room_closed;
        }
    };
    up(ended);
    Ok(())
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

async fn seat<G: Game>(hello: &Value, line: &Connection, rooms: &Rooms<G>) -> Result<Seated, &'static str> {
    let counts = &rooms.counts.server;
    if hello["rules"].as_str() != Some(&rooms.rules()) {
        // What has no rules to compare is no page at all; one with other rules is an old page.
        up(if hello["rules"].is_string() { &counts.hello_other_rules } else { &counts.hello_bad });
        return Err(OTHER_RULES);
    }
    let code = hello["room"].as_str().unwrap_or("").to_ascii_lowercase();
    if code.len() > 24 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        up(&counts.hello_bad);
        return Err("a room's code is letters, digits and dashes, 24 at most");
    }
    // One may fill or close between being found and being joined: look again.
    for _ in 0..3 {
        let room = rooms.find(&code, line.remote_address().ip()).map_err(|f| {
            let (count, why) = match f {
                Full::Room => (&counts.join_room_full, "that room is full"),
                Full::Server => (&counts.join_server_full, "the server is full"),
                Full::Share => (&counts.join_address_share, OWN_SHARE),
                Full::Pace => (&counts.join_address_pace, OWN_SHARE),
                // Said at once, as waiting for its answer would say in the end.
                Full::Stalled if code.is_empty() => (&counts.join_room_stalled, NONE_ANSWERING),
                Full::Stalled => (&counts.join_room_stalled, NO_ANSWER),
            };
            up(count);
            why
        })?;
        if let Some((room, who)) = room.join(line.clone()).await {
            return Ok(Seated { room, who });
        }
    }
    up(&counts.join_room_full);
    Err("that room is full")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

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
