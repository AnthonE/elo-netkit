//! Four ways a join or a stall was counted under no cause, under two, or under the wrong one.
//! Over real sockets: a player who goes between their hello and its answer; a path that isn't
//! ours; a room still making its game; and a stalled room on a server that may open no more.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use netkit_net::{Config, Server, serve};
use netkit_room::rules;
use netkit_room::toy::{Me, Pick, Picked, Push, SEATS, Thing, Toy};
use netkit_sim::{Events, Game, View, Who};
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint};

fn config() -> Config {
    Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, ..Config::default() }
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

/// A page's hello for `room`, by the rules of `G`.
fn hello<G: Game>(room: &str) -> String {
    format!("{{\"rules\":\"{:016x}\",\"room\":\"{room}\"}}\n", rules::<G>())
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

/// Waits until `done` (or for `most`), and says whether it was.
async fn until(most: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + most;
    while !done() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    done()
}

/// Every way a hello can end but in a session that plays: one count each.
const NOT_SEATED: &[&str] = &[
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
];
/// Every way a session that played can end.
const ENDED: &[&str] =
    &["ended_by_player", "ended_line_lost", "ended_room_closed", "ended_by_server", "ended_otherwise"];

#[tokio::test(flavor = "multi_thread")]
async fn whoever_says_hello_and_goes_before_the_answer_is_counted_once_like_everyone_else() {
    let s = serve::<Toy>(Config { rooms: 64, ..config() }).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);
    let sum = |names: &[&str]| names.iter().map(|name| n(name)).sum::<u64>();
    // People who press play and close the page a moment later: some before the server has
    // answered, some after.
    const PEOPLE: u64 = 120;
    let mut going = vec![];
    for k in 0..PEOPLE {
        let line = line(&s, "/play").await.unwrap();
        going.push(tokio::spawn(async move {
            let (mut tx, _rx) = line.open_bi().await.unwrap().await.unwrap();
            tx.write_all(hello::<Toy>("").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_micros(k % 20 * 250)).await;
            line.close(0u32.into(), b"closed the tab");
            line.closed().await;
        }));
    }
    for g in going {
        g.await.unwrap();
    }
    // Every hello is under one count and no two: those that played, and each way of not playing.
    let accounted = || n("hellos") == PEOPLE && n("hellos") == n("sessions_seated") + sum(NOT_SEATED);
    let all = until(Duration::from_secs(8), accounted).await;
    let each: Vec<_> = NOT_SEATED.iter().map(|name| (name, n(name))).filter(|(_, v)| *v > 0).collect();
    assert!(all, "{} hellos, {} sessions seated, and {each:?}", n("hellos"), n("sessions_seated"));
    // Those who went first are counted as that: the cause provoked moved its own count, and
    // nothing else is said of them (they were not refused, and nobody timed out).
    assert!(n("join_line_gone") > 0, "nobody went before their answer: {each:?}");
    assert_eq!(sum(NOT_SEATED), n("join_line_gone") + n("hello_never_came"), "{each:?}");
    // Every seat a room gave is a session that played or one of these, and every session that
    // played has ended, as the player's doing.
    assert!(until(Duration::from_secs(3), || n("sessions_seated") == sum(ENDED)).await);
    assert_eq!(
        (n("sessions_seated"), n("seated")),
        (n("ended_by_player"), n("hellos") - n("hello_never_came"))
    );
    assert!(
        until(Duration::from_secs(3), || n("left") + n("seats_swept") == n("seated")).await,
        "a seat is held"
    );

    // And someone who stays to read their answer is never one of them, however long they take
    // to say anything after: seated, and not counted gone.
    let gone = n("join_line_gone");
    let (stays, said) = say(&s, &hello::<Toy>("")).await;
    assert!(said.contains("\"seat\""), "{said}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((n("join_line_gone"), n("sessions_seated")), (gone, sum(ENDED) + 1));
    assert!(tokio::time::timeout(Duration::from_millis(200), stays.closed()).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_that_is_not_ours_is_counted_as_that_and_as_no_failed_handshake() {
    let s = serve::<Toy>(config()).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);
    for _ in 0..3 {
        assert!(line(&s, "/elsewhere").await.is_err());
    }
    assert!(until(Duration::from_secs(3), || n("handshakes_wrong_path") == 3).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        (n("handshakes_wrong_path"), n("handshakes_failed"), n("handshakes_timed_out")),
        (3, 0, 0),
        "one handshake under two causes"
    );
    // Every connection let in is under one count: a hello, or why there was none.
    assert_eq!((n("connections_admitted"), n("hellos")), (3, 0));
    // The right path, right after, is none of them.
    let (_l, said) = say(&s, &hello::<Toy>("")).await;
    assert!(said.contains("\"seat\""), "{said}");
    assert_eq!((n("handshakes_wrong_path"), n("handshakes_failed"), n("hellos")), (3, 0, 1));
}

/// While set, every room of `Hooked<K>` stops in its next step.
static STUCK: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
/// How long `Hooked<K>` takes to make (ms).
static MAKING: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The toy, slow to make or stuck when told to be. (`K`: a test's own, so none stalls another's.)
struct Hooked<const K: usize>(Toy);

impl<const K: usize> Game for Hooked<K> {
    const NAME: &'static str = "hooked";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        std::thread::sleep(Duration::from_millis(MAKING[K].load(Ordering::Relaxed)));
        Self(Toy::new(seed))
    }
    fn join(&mut self, seat: usize, who: Who) {
        self.0.join(seat, who);
    }
    fn leave(&mut self, seat: usize) {
        self.0.leave(seat);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        while STUCK[K].load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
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
async fn a_room_still_making_its_game_is_not_stalled_and_whoever_asks_for_it_waits_and_is_seated() {
    // A world that takes longer to make than a stall is called at, and less than a hello waits.
    MAKING[0].store(4_200, Ordering::Relaxed);
    let s = std::sync::Arc::new(serve::<Hooked<0>>(config()).await.unwrap());
    let n = |name: &str| s.counts().get(name).expect(name);
    let asked = Instant::now();
    let first = tokio::spawn({
        let s = s.clone();
        async move { say(&s, &hello::<Hooked<0>>("ours")).await }
    });
    // Their friend asks for it while it is being made, past the time a stall is called at.
    tokio::time::sleep(Duration::from_millis(3_300)).await;
    let (_friend, said) = say(&s, &hello::<Hooked<0>>("ours")).await;
    assert!(said.contains("\"seat\""), "a friend was turned away from a room being made: {said}");
    assert!(asked.elapsed() >= Duration::from_millis(4_200), "seated in a room with no game");
    let (_first, said) = first.await.unwrap();
    assert!(said.contains("\"seat\""), "{said}");
    // Nothing of it was a stall, a refusal or a wait run out.
    assert_eq!((n("rooms_stalled"), n("join_room_stalled"), n("join_no_answer")), (0, 0, 0));
    assert_eq!((n("rooms_opened"), n("sessions_seated")), (1, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn turned_away_for_a_stalled_room_is_counted_as_that_and_never_as_a_full_server() {
    // One room in all, for anyone, with a player in it and seats to spare.
    let s = serve::<Hooked<1>>(Config { rooms: 1, ..config() }).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);
    let anyone = hello::<Hooked<1>>("");
    let (first, said) = say(&s, &anyone).await;
    assert!(said.contains("\"seat\""), "{said}");
    // Its step does not come back.
    STUCK[1].store(true, Ordering::Relaxed);
    assert!(until(Duration::from_secs(6), || n("rooms_stalled") == 1).await);
    // Whoever presses play is told what is so: nothing is answering. The server is not full.
    let (_l, said) = say(&s, &anyone).await;
    assert!(said.contains("no room here is answering"), "{said}");
    assert_eq!(
        (n("join_room_stalled"), n("join_server_full")),
        (1, 0),
        "a hung game was called a full server"
    );
    // Nobody in the room was touched for it.
    assert!(tokio::time::timeout(Duration::from_millis(200), first.closed()).await.is_err());

    // The room comes back: the next to press play is seated in it...
    STUCK[1].store(false, Ordering::Relaxed);
    assert!(until(Duration::from_secs(3), || n("rooms_recovered") == 1).await);
    let mut seated = vec![first];
    for _ in 1..SEATS {
        let (l, said) = say(&s, &anyone).await;
        assert!(said.contains("\"seat\""), "{said}");
        seated.push(l);
    }
    // ...and when every seat there may be is taken, the server is full and is said to be.
    let (_l, said) = say(&s, &anyone).await;
    assert!(said.contains("the server is full"), "{said}");
    assert_eq!((n("join_room_stalled"), n("join_server_full")), (1, 1));
}
