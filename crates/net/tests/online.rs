//! A real server and real connections, on this machine.

use std::time::Duration;

use netkit_net::admit::Limits;
use netkit_net::bot::Bot;
use netkit_net::{Config, serve};
use netkit_room::toy::{SEATS, Toy, wander};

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
