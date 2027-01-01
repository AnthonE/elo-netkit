//! A real server and real connections, on this machine.

use std::sync::Arc;
use std::time::Duration;

use netkit_net::admit::Limits;
use netkit_net::bot::Bot;
use netkit_net::{Config, serve};
use netkit_room::rules;
use netkit_room::toy::{SEATS, Toy, wander};
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint};

fn config() -> Config {
    Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, rooms: 2, ..Config::default() }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_players_meet_and_a_third_with_a_code_does_not() {
    let s = serve::<Toy>(config()).await.unwrap();
    let cert = s.cert.clone();
    let join = |room: &'static str| Bot::<Toy>::join("127.0.0.1", s.udp, cert.as_deref(), room);
    let (mut a, mut b) = (join("").await.unwrap(), join("").await.unwrap());
    let c = join("Our-Room").await.unwrap();
    assert_eq!(a.room, b.room, "strangers are put together");
    assert_ne!(a.seat, b.seat);
    assert_eq!(c.room, "our-room");
    let run = Duration::from_secs(2);
    let (x, y) = tokio::join!(
        a.play(run, |b| wander(b.client.ticks().1, b.seat)),
        b.play(run, |b| wander(b.client.ticks().1, b.seat)),
    );
    x.unwrap();
    y.unwrap();
    for p in [&a, &b] {
        let (snapshot, input) = p.client.ticks();
        assert!(snapshot > 40, "about sixty snapshots in two seconds: {snapshot}");
        assert!(input > snapshot);
        assert!(p.client.me(p.now()).is_some());
        assert!(p.client.health().rtt_ms < 60.0, "{}", p.client.health().rtt_ms);
    }
    // Two rooms are all this server has.
    let e = join("another").await.err().unwrap().to_string();
    assert_eq!(e, "the server is full");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_room_says_so_and_a_seat_given_up_is_free() {
    let s = serve::<Toy>(Config { rooms: 1, ..config() }).await.unwrap();
    let cert = s.cert.clone();
    let join = || Bot::<Toy>::join("127.0.0.1", s.udp, cert.as_deref(), "full");
    let mut all = vec![];
    for _ in 0..SEATS {
        all.push(join().await.unwrap());
    }
    assert_eq!(join().await.err().unwrap().to_string(), "that room is full");
    drop(all.pop());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(join().await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_address_is_told_when_it_has_opened_its_share_of_the_rooms() {
    // This machine counted as any address would be.
    let limits = Limits { loopback_excepted: false, per_address: 64, ..Limits::default() };
    let s = serve::<Toy>(Config { rooms: 16, limits, ..config() }).await.unwrap();
    let cert = s.cert.clone();
    let join = |room: String| {
        let cert = cert.clone();
        async move { Bot::<Toy>::join("127.0.0.1", s.udp, cert.as_deref(), &room).await }
    };
    let mut held = vec![join("one".into()).await.unwrap(), join("two".into()).await.unwrap()];
    for k in 0..20 {
        let e = join(format!("more-{k}")).await.err().unwrap().to_string();
        assert!(e.starts_with("too many rooms were opened from your address"), "{e}");
    }
    // What it opened is still its to play in, with a friend.
    held.push(join("one".into()).await.unwrap());
    assert_eq!(held[2].room, "one");
    assert_ne!(held[2].seat, held[0].seat);
}

/// A line whose streams take `window` bytes unread, and no more until they are read: with a few,
/// a client that reads nothing can't be written to. It says hello for `room` and reads no answer,
/// and for as long as it is kept, it answers the server's pings.
async fn unread(udp: u16, cert: &str, room: &str, window: u32) -> Connection {
    let hash: Vec<u8> = (0..32).map(|k| u8::from_str_radix(&cert[2 * k..2 * k + 2], 16).unwrap()).collect();
    let mut config = ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_server_certificate_hashes([Sha256Digest::new(hash.try_into().unwrap())])
        .build();
    let mut transport = wtransport::quinn::TransportConfig::default();
    transport.stream_receive_window(window.into());
    transport.keep_alive_interval(Some(Duration::from_millis(500)));
    config.quic_config_mut().transport_config(Arc::new(transport));
    let line =
        Endpoint::client(config).unwrap().connect(format!("https://127.0.0.1:{udp}/play")).await.unwrap();
    let (mut tx, _rx) = line.open_bi().await.unwrap().await.unwrap();
    let hello = format!("{{\"rules\":\"{:016x}\",\"room\":\"{room}\"}}\n", rules::<Toy>());
    tx.write_all(hello.as_bytes()).await.unwrap();
    // (The stream is kept open with the line: its ends are leaked, as a page that forgot them.)
    std::mem::forget((tx, _rx));
    line
}

#[tokio::test(flavor = "multi_thread")]
async fn a_seat_is_not_held_by_a_line_that_takes_no_answer() {
    let s = serve::<Toy>(Config { rooms: 1, ..config() }).await.unwrap();
    let cert = s.cert.clone().unwrap();
    const ROOM: &str = "a-room-with-a-long-name";
    let join = || Bot::<Toy>::join("127.0.0.1", s.udp, Some(&cert), ROOM);
    let mut all = vec![];
    for _ in 1..SEATS {
        all.push(join().await.unwrap());
    }
    // The last seat goes to a line that can't be told so: the answer is longer than it takes.
    let stuck = unread(s.udp, &cert, ROOM, 16).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(join().await.err().unwrap().to_string(), "that room is full", "it took the seat");
    // It keeps its line up, and says nothing more. The seat is not its for that.
    let let_go = tokio::time::timeout(Duration::from_secs(8), stuck.closed()).await;
    assert!(let_go.is_ok(), "a line that never took its answer was kept");
    tokio::time::sleep(Duration::from_millis(300)).await;
    all.push(join().await.expect("the seat it held is free"));
    assert_eq!(s.counts().get("join_answer_unsent"), Some(1), "and it is counted as what it was");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_reader_with_room_for_its_answer_keeps_its_seat() {
    let s = serve::<Toy>(Config { rooms: 1, ..config() }).await.unwrap();
    let cert = s.cert.clone().unwrap();
    // It reads nothing either, but the answer fits in what it takes unread: it was told, and is
    // a player, however long it is before it looks.
    let slow = unread(s.udp, &cert, "slow", 256).await;
    let gone = tokio::time::timeout(Duration::from_secs(7), slow.closed()).await;
    assert!(gone.is_err(), "a player who was answered lost their line: {gone:?}");
    let mut all = vec![];
    for _ in 1..SEATS {
        all.push(Bot::<Toy>::join("127.0.0.1", s.udp, Some(&cert), "slow").await.unwrap());
    }
    let e = Bot::<Toy>::join("127.0.0.1", s.udp, Some(&cert), "slow").await.err().unwrap();
    assert_eq!(e.to_string(), "that room is full", "and their seat is still theirs");
}
