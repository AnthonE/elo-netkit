//! One player's connection: a hello on a stream, then datagrams both ways until either hangs up.

use std::time::{Duration, Instant};

use netkit_sim::Game;
use netkit_sim::wire::MAX_DATAGRAM;
use serde_json::{Value, json};
use wtransport::{Connection, VarInt};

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

async fn play<G: Game>(line: &Connection, rooms: &Rooms<G>) -> anyhow::Result<()> {
    let (mut tx, mut rx) = tokio::time::timeout(HELLO, line.accept_bi()).await??;
    let hello = tokio::time::timeout(HELLO, async {
        let mut said = Vec::new();
        let mut buf = [0u8; 256];
        while !said.contains(&b'\n') && said.len() < HELLO_MOST {
            let Some(n) = rx.read(&mut buf).await? else { break };
            said.extend_from_slice(&buf[..n]);
        }
        anyhow::Ok(said)
    })
    .await??;
    let hello: Value = serde_json::from_slice(&hello).unwrap_or(Value::Null);
    // A room whose thread is stuck answers nobody: the seat kept for them is given back, and they
    // are told, as they would never be by waiting.
    let seated = tokio::time::timeout(HELLO, seat(&hello, line, rooms)).await.unwrap_or(Err(NO_ANSWER));
    let answer = match &seated {
        Ok(s) => json!({ "seat": s.who.seat, "room": s.room.code }),
        Err(why) => json!({ "error": why }),
    };
    // Their seat is taken by now, and a line that lets nothing be written to it (no credit on the
    // stream, while it answers pings) would hold it without playing: the answer goes in time, or
    // the seat goes to someone who is there.
    match tokio::time::timeout(HELLO, tx.write_all(format!("{answer}\n").as_bytes())).await {
        Ok(written) => written?,
        Err(_) => {
            line.close(VarInt::from_u32(2), b"the answer to your hello could not be sent");
            anyhow::bail!("the hello's answer could not be written in {HELLO:?}");
        }
    }
    let Ok(seated) = seated else {
        // Give the answer time to arrive before the line goes, and them time to hang up first.
        let _ = tokio::time::timeout(HELLO, line.closed()).await;
        return Ok(());
    };

    let (mut allowed, mut last) = (BURST, Instant::now());
    while let Ok(datagram) = line.receive_datagram().await {
        let at = Instant::now();
        allowed = (allowed + (at - last).as_secs_f64() * RATE).min(BURST);
        last = at;
        if allowed < 1.0 || datagram.len() > MAX_DATAGRAM {
            continue;
        }
        allowed -= 1.0;
        if !seated.room.hear(seated.who, datagram, at) {
            line.close(VarInt::from_u32(1), b"the match closed");
            break;
        }
    }
    Ok(())
}

async fn seat<G: Game>(hello: &Value, line: &Connection, rooms: &Rooms<G>) -> Result<Seated, &'static str> {
    if hello["rules"].as_str() != Some(&rooms.rules()) {
        return Err(OTHER_RULES);
    }
    let code = hello["room"].as_str().unwrap_or("").to_ascii_lowercase();
    if code.len() > 24 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("a room's code is letters, digits and dashes, 24 at most");
    }
    // One may fill or close between being found and being joined: look again.
    for _ in 0..3 {
        let room = rooms.find(&code, line.remote_address().ip()).map_err(|f| match f {
            Full::Room => "that room is full",
            Full::Server => "the server is full",
            Full::Share => OWN_SHARE,
        })?;
        if let Some((room, who)) = room.join(line.clone()).await {
            return Ok(Seated { room, who });
        }
    }
    Err("that room is full")
}
