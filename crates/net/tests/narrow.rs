//! A line whose other end takes smaller datagrams than the kit's largest. QUIC refuses one that
//! is over what the peer said it takes, so a seat was never sent what filled a datagram: the
//! world as it is told to someone new. Over real sockets, 120 things of which 8 move: a peer
//! that takes 800 bytes, or 300, is sent them all in parts of that size, nothing refused, where
//! it had the 8 and never the rest; and one that takes far less than the game can be sent in
//! is refused every datagram, and counted. (One that takes only a little less is not held
//! here: QUIC takes what the room makes for it, and the peer closes its own line on that as a
//! protocol error, `oversized datagram`. Tried one at a time for this game, whose least is 39
//! bytes: a peer that says 42 to 70 closes, one that says 41 is refused them all, and one that
//! says 71 is sent to.)
//!
//! (The peer is the transport library's own, which says it takes what it keeps room for: one
//! datagram of that size at a time. Of a tick's three parts come at once it keeps one, so the
//! world reaches it a part a tick, and a match that needs more than a part every tick would
//! reach it only in part. That is the peer's room and not the line's, and no part a tick is
//! spared for it.)

use std::sync::Arc;
use std::time::{Duration, Instant};

use netkit_client::Client;
use netkit_net::{Config, Server, serve};
use netkit_room::{Replica, rules};
use netkit_sim::math::{cos, sin};
use netkit_sim::wire::MAX_DATAGRAM;
use netkit_sim::{Events, Game, View, record};
use wtransport::config::QuicTransportConfig;
use wtransport::tls::Sha256Digest;
use wtransport::tls::client::{ServerHashVerification, build_default_tls_config};
use wtransport::{ClientConfig, Endpoint};

record! { struct Mover { x: range(-50.0, 50.0, 14), y: range(-50.0, 50.0, 14), facing: angle(8), hue: bits(5), score: int(12) } }
record! { struct Own { x: float, y: float } }

/// Things in everyone's sight, eight of which move: more than a datagram of them to someone new,
/// and little a tick after.
const HERD: usize = 120;

struct Herd(u32);

impl Game for Herd {
    const NAME: &'static str = "narrow";
    const SEATS: usize = 2;
    const MAX_ENTITIES: usize = 256;
    type Input = ();
    type Act = ();
    type Me = Own;
    type Entity = Mover;
    type Event = ();

    fn new(_: u64) -> Self {
        Herd(0)
    }
    fn step(&mut self, _: &[()], _: &mut Events<()>) {
        self.0 += 1;
    }
    fn view(&self, _: usize, see: &mut View<'_, Mover>) {
        for k in 0..HERD {
            // (Eight of them move.)
            let a = if k < 8 { self.0 as f32 * 0.03 } else { 0.0 } + k as f32;
            let m =
                Mover { x: 40.0 * cos(a), y: 40.0 * sin(a * 0.7), facing: a, hue: k as u32 % 32, score: 0 };
            see.put(k, &m);
        }
    }
    fn me(&self, _: usize) -> Own {
        Own { x: self.0 as f32 * 0.1, y: 1.0 }
    }
    fn hash(&self) -> u64 {
        u64::from(self.0)
    }
}

/// What a page whose end takes datagrams of `takes` bytes had of the match after `secs`: the
/// things it has, whether it has its own state, and the largest datagram that came.
async fn heard(server: &Server, takes: Option<usize>, secs: f64) -> (usize, bool, usize) {
    let cert = server.cert.clone().unwrap();
    let hash: Vec<u8> = (0..32).map(|k| u8::from_str_radix(&cert[2 * k..2 * k + 2], 16).unwrap()).collect();
    let bind = ClientConfig::builder().with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4);
    let pin = Sha256Digest::new(hash.try_into().unwrap());
    let config = match takes {
        // (What an end says it takes is what it keeps room for.)
        Some(takes) => {
            let mut quic = QuicTransportConfig::default();
            quic.datagram_receive_buffer_size(Some(takes));
            let roots = Arc::new(wtransport::tls::rustls::RootCertStore::empty());
            let pinned = Arc::new(ServerHashVerification::new([pin]));
            bind.with_custom_tls_and_transport(build_default_tls_config(roots, Some(pinned)), quic).build()
        }
        None => bind.with_server_certificate_hashes([pin]).build(),
    };
    let line = Endpoint::client(config)
        .unwrap()
        .connect(format!("https://127.0.0.1:{}/play", server.udp))
        .await
        .unwrap();
    let (mut tx, mut rx) = line.open_bi().await.unwrap().await.unwrap();
    tx.write_all(format!("{{\"rules\":\"{:016x}\",\"room\":\"\"}}\n", rules::<Herd>()).as_bytes())
        .await
        .unwrap();
    let (mut said, mut buf) = (Vec::new(), [0u8; 256]);
    while !said.contains(&b'\n') {
        let n = match rx.read(&mut buf).await {
            Ok(n) => n,
            Err(e) => panic!("{e}: {}", line.closed().await),
        };
        let Some(n) = n else { break };
        said.extend_from_slice(&buf[..n]);
    }
    assert!(
        said.starts_with(b"{\"room\"") || said.starts_with(b"{\"seat\""),
        "{}",
        String::from_utf8_lossy(&said)
    );

    let mut client = Client::<Herd>::new();
    let (began, mut largest) = (Instant::now(), 0);
    let now = || began.elapsed().as_secs_f64() + 1.0;
    let mut frames = tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(Herd::TICK_HZ)));
    while now() < 1.0 + secs {
        tokio::select! {
            d = line.receive_datagram() => {
                let d = d.unwrap();
                largest = largest.max(d.len());
                let _ = client.receive(&d, now());
            }
            _ = frames.tick() => {
                let mut buf = [0; 1_200];
                if client.update(now(), ()) && let Some(n) = client.packet(now(), &mut buf) {
                    let _ = line.send_datagram(&buf[..n]);
                }
            }
        }
    }
    let had = (client.newest_things().count(), client.me_now().is_some(), largest);
    line.close(0u32.into(), b"");
    tokio::time::sleep(Duration::from_millis(100)).await;
    had
}

fn config() -> Config {
    Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, ..Config::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_takes_smaller_datagrams_is_sent_the_match_in_parts_that_size() {
    let server = serve::<Herd>(config()).await.unwrap();
    let count = |name| server.counts().get(name).unwrap();
    println!("peer takes   things  own  largest  seated narrow  refused as too large");
    let row = |takes: &str, (things, own, largest): (usize, bool, usize)| {
        let (narrow, refused) = (count("seated_narrow"), count("send_too_large"));
        println!("{takes:<10} {things:>8} {own:>4} {largest:>8} {narrow:>14} {refused:>21}");
        (things, own, largest, narrow, refused)
    };
    // Any page, as it was: the kit's own size.
    let (things, own, largest, narrow, refused) = row("the most", heard(&server, None, 3.0).await);
    assert!(things == HERD && own && largest > 800 && largest <= MAX_DATAGRAM, "{things}, {largest}");
    assert_eq!((narrow, refused), (0, 0));
    // One whose end takes less: the match, in parts it takes, and nothing refused.
    for (nth, takes) in [(1, 800), (2, 300)] {
        let (things, own, largest, narrow, refused) =
            row(&takes.to_string(), heard(&server, Some(takes), 3.0).await);
        assert!(things == HERD && own, "{takes}: {things} things");
        assert!(largest > takes * 3 / 4 && largest < takes, "{takes}: {largest}");
        assert_eq!((narrow, refused), (nth, 0));
    }
    assert_eq!(Replica::<Herd>::LEAST, 39);
    // One that takes far less than its own state and an event: nothing fits, and that is
    // counted. (Forty: from 42 it is another story, at the top.)
    let (things, own, _, narrow, refused) = row("40", heard(&server, Some(40), 3.0).await);
    assert_eq!((things, own, narrow), (0, false, 3));
    assert!(refused >= 60, "{refused}");
}
