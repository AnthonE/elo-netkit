//! Nothing the server drops, refuses or ends goes without a count, and `/status.json` serves them
//! all. Over real sockets: an honest match moves no count of a drop or a refusal; each cause,
//! provoked, moves its own; a room whose thread stops ticking is reported stalled and offered to
//! nobody, with nobody in it touched, and is a room again when it ticks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use netkit_net::admit::Limits;
use netkit_net::bot::Bot;
use netkit_net::{Config, Server, serve};
use netkit_room::rules;
use netkit_room::toy::{Me, Pick, Picked, Push, SEATS, Thing, Toy, wander};
use netkit_sim::{Events, Game, View, Who};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint};

fn config() -> Config {
    Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, ..Config::default() }
}

/// `/status.json`, as anyone may fetch it.
async fn status(server: &Server) -> Value {
    let mut s = tokio::net::TcpStream::connect(server.http).await.unwrap();
    s.write_all(b"GET /status.json HTTP/1.0\r\nHost: here\r\n\r\n").await.unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).await.unwrap();
    serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// Waits until `/status.json` is as `want` says (or five seconds have passed), and returns it.
async fn status_when(server: &Server, want: impl Fn(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let now = status(server).await;
        if want(&now) || Instant::now() > end {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A line to the server's game port at `path`, as a page opens one.
async fn line(server: &Server, path: &str) -> Result<Connection, wtransport::error::ConnectingError> {
    let cert = server.cert.clone().unwrap();
    let hash: Vec<u8> = (0..32).map(|k| u8::from_str_radix(&cert[2 * k..2 * k + 2], 16).unwrap()).collect();
    let config = ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_server_certificate_hashes([Sha256Digest::new(hash.try_into().unwrap())])
        .keep_alive_interval(Some(Duration::from_millis(500)))
        .build();
    Endpoint::client(config).unwrap().connect(format!("https://127.0.0.1:{}{path}", server.udp)).await
}

/// Says `hello` on a new line, and reads the answer. The line is kept up, and says nothing more.
async fn say(server: &Server, hello: &str) -> (Connection, String) {
    let line = line(server, "/play").await.unwrap();
    let (mut tx, mut rx) = line.open_bi().await.unwrap().await.unwrap();
    tx.write_all(hello.as_bytes()).await.unwrap();
    let (mut said, mut buf) = (Vec::new(), [0u8; 256]);
    while !said.contains(&b'\n') {
        let Some(n) = rx.read(&mut buf).await.unwrap() else { break };
        said.extend_from_slice(&buf[..n]);
    }
    // (The stream is kept open with the line: its ends are leaked, as a page that forgot them.)
    std::mem::forget((tx, rx));
    (line, String::from_utf8(said).unwrap())
}

/// A page's hello for `room`, by the rules of `G`.
fn hello<G: Game>(room: &str) -> String {
    format!("{{\"rules\":\"{:016x}\",\"room\":\"{room}\"}}\n", rules::<G>())
}

/// Every count that is a drop, a refusal or a fault: what an honest player on a line that works
/// never moves. (Not among them: what counts the ordinary, as `seated`, `left` and the ticks;
/// `after_leaving`, which a player's last datagrams are when they go; and `late` and `overran`,
/// which are this machine's doing.)
const NEVER_HONESTLY: &[&str] = &[
    "connections_retried",
    "refused_quic_full",
    "refused_server_full",
    "refused_address_share",
    "refused_address_pace",
    "refused_address_stalled",
    "handshakes_failed",
    "handshakes_wrong_path",
    "handshakes_timed_out",
    "hello_never_came",
    "hello_timed_out",
    "hello_bad",
    "hello_other_rules",
    "join_room_full",
    "join_server_full",
    "join_address_share",
    "join_address_pace",
    "join_address_seats",
    "join_room_stalled",
    "join_seat_gone",
    "join_stopping",
    "join_no_answer",
    "join_answer_unsent",
    "join_line_gone",
    "ended_line_lost",
    "ended_room_closed",
    "ended_by_server",
    "ended_otherwise",
    "dropped_over_rate",
    "dropped_too_large",
    "rooms_failed",
    "rooms_stalled",
    "no_randomness",
    "inbox_full",
    "malformed",
    "inputs_ahead",
    "acts_out_of_window",
    "acts_deferred",
    "events_dropped",
    "event_gaps",
    "retold_dropped",
    "send_crowded",
    "send_too_large",
    "send_refused",
    "found_full",
    "seats_swept",
    "back_refused",
];

fn moved(counts: &Value) -> Vec<(&'static str, u64)> {
    NEVER_HONESTLY.iter().map(|n| (*n, counts[*n].as_u64().expect(n))).filter(|(_, v)| *v > 0).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_honest_match_moves_no_count_of_a_drop_or_a_refusal_and_status_says_how_it_went() {
    let s = serve::<Toy>(config()).await.unwrap();
    let join = || Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "");
    let (mut a, mut b) = (join().await.unwrap(), join().await.unwrap());
    let run = Duration::from_secs(2);
    let (x, y) = tokio::join!(
        a.play(run, |b| wander(b.client.ticks().1, b.seat)),
        b.play(run, |b| wander(b.client.ticks().1, b.seat)),
    );
    x.unwrap();
    y.unwrap();
    let now = status(&s).await;
    // What it always said, it says still.
    assert_eq!((now["players"].as_u64(), now["max_players"].as_u64()), (Some(2), Some(16 * SEATS as u64)));
    assert_eq!(now["connections"], 2);
    let room = &now["rooms"][0];
    assert_eq!((room["room"].as_str(), room["players"].as_u64()), (Some(a.room.as_str()), Some(2)));
    let ticks = room["ticks"].as_u64().unwrap();
    assert!((50..80).contains(&ticks), "{ticks} ticks in two seconds");
    assert!(
        room["late"].is_u64()
            && room["longest_us"].as_u64() > Some(0)
            && room["bytes_out"].as_u64() > Some(0)
    );
    // The tick's own health: none took longer than a tick lasts, and the worst lately is there
    // and is no more than the longest ever.
    assert_eq!((room["overran"].as_u64(), room["stalled"].as_bool()), (Some(0), Some(false)));
    assert!(room["worst_us"].as_u64() > Some(0) && room["worst_us"].as_u64() <= room["longest_us"].as_u64());
    assert_eq!(now["rooms_stalled"], 0);
    // Not one count of a drop, a refusal or a fault moved, in the server's or the room's.
    assert_eq!(moved(&now["counts"]), [], "an honest match was counted against");
    for name in ["inbox_full", "malformed", "send_crowded", "seats_swept", "events_dropped"] {
        assert_eq!(room["counts"][name], 0, "{name}");
    }
    // What did happen is counted as it was: two came in and sat down, and were heard.
    let c = &now["counts"];
    let n = |name: &str| c[name].as_u64().expect(name);
    assert_eq!((n("connections_admitted"), n("hellos"), n("sessions_seated"), n("seated")), (2, 2, 2, 2));
    assert_eq!((n("rooms_opened"), n("ticks")), (1, ticks));
    assert!(n("datagrams_heard") > 100 && n("datagrams_out") >= 2 * (ticks - 2));
    assert_eq!(room["counts"]["datagrams_in"], c["datagrams_in"], "one room: its counts are the sum");
    // And the same numbers are the server's own, for whoever embeds it.
    assert_eq!(s.counts().get("sessions_seated"), Some(2));

    // They go, as players do. That is counted as their doing, and as nothing else.
    drop((a, b));
    let now =
        status_when(&s, |now| now["counts"]["ended_by_player"] == 2 && now["counts"]["left"] == 2).await;
    let n = |name: &str| now["counts"][name].as_u64().expect(name);
    assert_eq!((n("ended_by_player"), n("left"), now["players"].as_u64()), (2, 2, Some(0)));
    assert_eq!(moved(&now["counts"]), []);
    // Every datagram that came in is accounted for: taken up, or under why it was not.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let now = status(&s).await;
    let n = |name: &str| now["counts"][name].as_u64().expect(name);
    assert_eq!(
        n("datagrams_heard"),
        n("datagrams_in")
            + n("after_leaving")
            + n("inbox_full")
            + n("dropped_over_rate")
            + n("dropped_too_large")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn each_refusal_and_each_drop_moves_the_count_of_its_cause() {
    // This machine counted as any address: one room of its own by a code.
    let limits = Limits { loopback_excepted: false, per_address: 64, ..Limits::default() };
    let s = serve::<Toy>(Config { rooms: 2, limits, ..config() }).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);

    // A line that never says hello, left waiting while the rest goes on.
    let silent = line(&s, "/play").await.unwrap();
    // One that goes before it has.
    line(&s, "/play").await.unwrap().close(0u32.into(), b"changed my mind");
    // A path that isn't ours.
    assert!(line(&s, "/elsewhere").await.is_err());
    // A page of another version; something that is no page; a code no page sends.
    let (_l, said) = say(&s, "{\"rules\":\"0123456789abcdef\",\"room\":\"\"}\n").await;
    assert!(said.contains("different versions"), "{said}");
    say(&s, "GET / HTTP/1.1\n").await;
    let (_l, said) = say(&s, &hello::<Toy>("no spaces")).await;
    assert!(said.contains("letters, digits and dashes"), "{said}");
    assert_eq!((n("hello_other_rules"), n("hello_bad"), n("handshakes_wrong_path")), (1, 2, 1));
    assert_eq!((n("handshakes_failed"), n("handshakes_timed_out")), (0, 0), "each under one cause");

    // A room of its own, and a second by another code: past its share.
    let (seated, said) = say(&s, &hello::<Toy>("ours")).await;
    assert!(said.contains("\"seat\""), "{said}");
    let (_l, said) = say(&s, &hello::<Toy>("another")).await;
    assert!(said.contains("too many rooms") && said.contains("\"code\":\"address_rooms\""), "{said}");
    assert_eq!(n("join_address_share"), 1);
    // The room filled, and one more asks for it.
    let mut others = vec![];
    for _ in 1..SEATS {
        others.push(Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "ours").await.unwrap());
    }
    let (_l, said) = say(&s, &hello::<Toy>("ours")).await;
    // (In words for the player, and by a code their page can tell from the others.)
    assert!(said.contains("that room is full") && said.contains("\"code\":\"room_full\""), "{said}");
    assert_eq!((n("join_room_full"), n("sessions_seated")), (1, SEATS as u64));
    // (Someone who asks for anyone's room is not turned away for any of that: one is opened.)
    let _anyone = Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "").await.unwrap();
    assert_eq!((n("rooms_opened"), n("join_server_full")), (2, 0));

    // What a seated line sends that no page would: something that is no packet...
    seated.send_datagram([0xFF; 3]).unwrap();
    // ...something larger than any page sends (once the path is known to carry it)...
    let too_large = [0u8; netkit_sim::wire::MAX_DATAGRAM + 40];
    for _ in 0..40 {
        if seated.send_datagram(too_large).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let now =
        status_when(&s, |now| now["counts"]["malformed"] == 1 && now["counts"]["dropped_too_large"] == 1)
            .await;
    assert_eq!(
        (now["counts"]["malformed"].as_u64(), now["counts"]["dropped_too_large"].as_u64()),
        (Some(1), Some(1))
    );
    // ...and far more at once than a page sends in a second: those past the rate are dropped.
    for _ in 0..600 {
        seated.send_datagram([0xFF; 3]).unwrap();
    }
    let now = status_when(&s, |now| now["counts"]["datagrams_heard"].as_u64() >= Some(602)).await;
    let c = |name: &str| now["counts"][name].as_u64().expect(name);
    assert!(c("dropped_over_rate") >= 300, "{} of 600 were past the rate", c("dropped_over_rate"));
    // Each is under one cause and no two: what came in is what was taken up and what was not.
    let now = status_when(&s, |now| {
        let c = |name: &str| now["counts"][name].as_u64().unwrap();
        c("datagrams_heard") == c("datagrams_in") + c("dropped_over_rate") + c("dropped_too_large")
    })
    .await;
    let c = |name: &str| now["counts"][name].as_u64().expect(name);
    assert_eq!(c("datagrams_heard"), c("datagrams_in") + c("dropped_over_rate") + c("dropped_too_large"));
    assert_eq!(c("malformed"), c("datagrams_in"), "all that got as far as the room was no packet");
    // None of it cost the sender their seat, or anyone theirs.
    assert_eq!((now["players"].as_u64(), n("seats_swept")), (Some(SEATS as u64 + 1), 0));
    assert!(tokio::time::timeout(Duration::from_millis(200), seated.closed()).await.is_err());

    // The line that never said hello has been given up on by now, and counted so; and the one
    // that left first as one that never did.
    let _ = tokio::time::timeout(Duration::from_secs(6), silent.closed()).await;
    assert_eq!((n("hello_timed_out"), n("hello_never_came")), (1, 1));
    // And the server stops: the lines it closes are counted as its doing.
    s.stop();
    let end = Instant::now() + Duration::from_secs(3);
    while n("ended_by_server") < SEATS as u64 + 1 && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        (n("ended_by_server"), n("ended_by_player"), n("ended_room_closed")),
        (SEATS as u64 + 1, 0, 0)
    );
    drop(others);
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_and_rooms_refused_for_being_too_many_are_counted_by_which_limit() {
    // One room in all: a second is asked for, and the server is full.
    let s = serve::<Toy>(Config { rooms: 1, ..config() }).await.unwrap();
    let _first = Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "ours").await.unwrap();
    let second = Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "theirs").await;
    assert_eq!(second.err().unwrap().to_string(), "the server is full");
    assert_eq!((s.counts().get("join_server_full"), s.counts().get("join_room_full")), (Some(1), Some(0)));

    // Two connections an address, this machine counted as any.
    let limits = Limits { loopback_excepted: false, per_address: 2, ..Limits::default() };
    let s = serve::<Toy>(Config { limits, ..config() }).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);
    let join = || Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "");
    let held = (join().await.unwrap(), join().await.unwrap());
    // A third while it holds two is past its share.
    assert!(join().await.is_err());
    assert_eq!((n("refused_address_share"), n("refused_address_pace"), n("connections_admitted")), (1, 0, 2));
    // With neither held any more, a third so soon is past what it may open in one while.
    drop(held);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(join().await.is_err());
    assert_eq!((n("refused_address_share"), n("refused_address_pace"), n("connections_admitted")), (1, 1, 2));
    assert_eq!(n("refused_server_full") + n("refused_quic_full"), 0);
}

/// Once set, every room of [`Sticky`] stops in its next step, for as long as it is set.
static STUCK: AtomicBool = AtomicBool::new(false);
/// Once set, every room of [`Sticky`] panics in its next step.
static BROKEN: AtomicBool = AtomicBool::new(false);

/// The toy, until it is told to get stuck or to break.
struct Sticky(Toy);

impl Game for Sticky {
    const NAME: &'static str = "sticky";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Self(Toy::new(seed))
    }
    fn join(&mut self, seat: usize, who: Who) {
        self.0.join(seat, who);
    }
    fn leave(&mut self, seat: usize) {
        self.0.leave(seat);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        while STUCK.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!BROKEN.load(Ordering::Relaxed), "a game that breaks (this test's own)");
        self.0.step(inputs, events);
    }
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        self.0.view(seat, see);
    }
    fn me(&self, seat: usize) -> Me {
        self.0.me(seat)
    }
    fn predict(me: &mut Me, i: &Push) {
        Toy::predict(me, i);
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_that_stops_ticking_is_reported_and_offered_to_nobody_and_nobody_in_it_is_touched() {
    let s = serve::<Sticky>(config()).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);
    // Two rooms with a player in each: one by its code, one for anyone.
    let (ours, said) = say(&s, &hello::<Sticky>("ours")).await;
    assert!(said.contains("\"seat\""), "{said}");
    let (anyones, said) = say(&s, &hello::<Sticky>("")).await;
    let open: Value = serde_json::from_str(&said).unwrap();
    // Rooms that tick are never reported, however long they are watched (past the time a stall
    // is called at): and whoever asks for one is seated.
    tokio::time::sleep(Duration::from_millis(3_300)).await;
    let now = status(&s).await;
    assert_eq!((now["rooms_stalled"].as_u64(), n("rooms_stalled")), (Some(0), 0));
    let (friend, said) = say(&s, &hello::<Sticky>("ours")).await;
    assert!(said.contains("\"seat\""), "a room that ticks turned someone away: {said}");

    // Their threads stop: a step that does not come back.
    STUCK.store(true, Ordering::Relaxed);
    let now = status_when(&s, |now| now["rooms_stalled"] == 2).await;
    assert_eq!(now["rooms_stalled"], 2, "{now}");
    assert!(now["rooms"].as_array().unwrap().iter().all(|r| r["stalled"] == true), "each is named: {now}");
    assert_eq!((n("rooms_stalled"), n("rooms_recovered"), n("rooms_failed")), (2, 0, 0));
    // It is still counted as the room it is, with its players in it.
    assert_eq!((now["players"].as_u64(), now["rooms"].as_array().unwrap().len()), (Some(3), 2));
    // Whoever asks for the stalled room by its code is told at once, not after a wait...
    let asked = Instant::now();
    let (_l, said) = say(&s, &hello::<Sticky>("ours")).await;
    assert!(said.contains("that room is not answering"), "{said}");
    assert!(asked.elapsed() < Duration::from_secs(2), "they waited {:?} to be told", asked.elapsed());
    assert_eq!((n("join_room_stalled"), n("join_no_answer")), (1, 0));
    // ...and whoever asks for anyone's is not put in the stalled one: a new one is opened.
    let (_new, said) = say(&s, &hello::<Sticky>("")).await;
    let fresh: Value = serde_json::from_str(&said).unwrap();
    assert!(fresh["seat"].is_u64() && fresh["room"] != open["room"], "{said}");
    // Nobody in a stalled room is hung up on, and the room is not ended: it may come back.
    for l in [&ours, &anyones, &friend] {
        assert!(tokio::time::timeout(Duration::from_millis(200), l.closed()).await.is_err());
    }

    // It does. It is a room again, said so and counted so, and takes whoever asks for it.
    STUCK.store(false, Ordering::Relaxed);
    let now = status_when(&s, |now| now["rooms_stalled"] == 0).await;
    assert_eq!(now["rooms_stalled"], 0, "{now}");
    assert_eq!(n("rooms_recovered"), n("rooms_stalled"));
    let (_back, said) = say(&s, &hello::<Sticky>("ours")).await;
    assert!(said.contains("\"seat\""), "{said}");
    // The stall shows in the tick's own health: a tick that long overran, and is the worst lately.
    let room = now["rooms"].as_array().unwrap().iter().find(|r| r["room"] == open["room"]).unwrap();
    assert!(room["overran"].as_u64() >= Some(1) && room["worst_us"].as_u64() > Some(500_000), "{room}");

    // A game that panics ends its rooms: counted as failed, and as neither stalled nor closed.
    let stalled = n("rooms_stalled");
    BROKEN.store(true, Ordering::Relaxed);
    let now = status_when(&s, |now| now["rooms"].as_array().unwrap().is_empty()).await;
    assert_eq!(now["rooms"].as_array().unwrap().len(), 0, "{now}");
    assert_eq!((n("rooms_failed"), n("rooms_opened"), n("rooms_stalled")), (3, 3, stalled));
    assert_eq!((now["rooms_stalled"].as_u64(), n("rooms_closed_empty")), (Some(0), 0));
    // A player of one learns it when they next send, and their session is counted as ended so.
    ours.send_datagram([0u8; 3]).unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(3), ours.closed()).await;
    assert!(closed.is_ok(), "a player of a room that is over was kept");
    let end = Instant::now() + Duration::from_secs(2);
    while n("ended_room_closed") < 1 && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(n("ended_room_closed"), 1);
    BROKEN.store(false, Ordering::Relaxed);
}
