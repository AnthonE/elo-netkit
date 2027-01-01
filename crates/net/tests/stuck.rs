//! A room whose thread is stuck (a game's `step` that never comes back) answers nobody. Whoever
//! says hello for it is told so, and their line is then closed whether or not they hang up: the
//! seat they asked for is still in that room's hands with their line in it, and a line left up
//! there would be a connection nobody counts, kept alive by the server's own pings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use netkit_net::bot::Bot;
use netkit_net::{Config, Server, serve};
use netkit_room::rules;
use netkit_room::toy::{Me, Pick, Picked, Push, SEATS, Thing, Toy};
use netkit_sim::{Events, Game, View, Who};
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint};

/// Once set, every room of [`Sticky`] stops in its next step for good.
static STUCK: AtomicBool = AtomicBool::new(false);

/// The toy, until it is told to get stuck.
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

/// Says hello for `room` as a page does, and reads the answer. Then it only keeps its line up.
async fn hello(server: &Server, room: &str) -> (Connection, String) {
    let cert = server.cert.clone().unwrap();
    let hash: Vec<u8> = (0..32).map(|k| u8::from_str_radix(&cert[2 * k..2 * k + 2], 16).unwrap()).collect();
    let config = ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_server_certificate_hashes([Sha256Digest::new(hash.try_into().unwrap())])
        .keep_alive_interval(Some(Duration::from_millis(500)))
        .build();
    let url = format!("https://127.0.0.1:{}/play", server.udp);
    let line = Endpoint::client(config).unwrap().connect(url).await.unwrap();
    let (mut tx, mut rx) = line.open_bi().await.unwrap().await.unwrap();
    let hello = format!("{{\"rules\":\"{:016x}\",\"room\":\"{room}\"}}\n", rules::<Sticky>());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_told_its_room_is_not_answering_is_closed_though_it_never_hangs_up() {
    let config = Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, ..Config::default() };
    let s = serve::<Sticky>(config).await.unwrap();
    // A room is opened and played in...
    let first = Bot::<Sticky>::join("127.0.0.1", s.udp, s.cert.as_deref(), "ours").await.unwrap();
    drop(first);
    // ...and a room nobody asked to be stuck is not: whoever is answered keeps their line, for
    // as long as they like and well past every deadline here.
    let (seated, answer) = hello(&s, "ours").await;
    assert!(answer.contains("\"seat\""), "an honest hello got: {answer}");

    STUCK.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Now it answers nobody. They are told, in time and in words...
    let (line, answer) = tokio::time::timeout(Duration::from_secs(8), hello(&s, "ours")).await.unwrap();
    assert!(answer.contains("that room is not answering"), "{answer}");
    assert_eq!(s.counts().get("join_no_answer"), Some(1), "counted as what it was");
    // ...and having read them, they stay: the server is the one to hang up.
    let closed = tokio::time::timeout(Duration::from_secs(8), line.closed()).await;
    assert!(closed.is_ok(), "a line with no seat and no session was kept up");
    // With it goes the connection: QUIC holds the seated one's, and no other.
    let mut held = s.connections();
    for _ in 0..60 {
        if held == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        held = s.connections();
    }
    assert_eq!(held, 1, "connections nobody counts");
    // The one who was seated before it stuck was not hung up on for any of this.
    assert!(tokio::time::timeout(Duration::from_millis(300), seated.closed()).await.is_err());
}
