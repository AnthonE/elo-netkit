//! What QUIC really holds, over real sockets. A peer that finishes QUIC's handshake but grants
//! the server no stream to write on, so that its SETTINGS can never go, is let go once the
//! handshake's deadline passes, however long it keeps its line alive, and so is one that leaves
//! the handshakes undone any other way there is: each was the transport library's leak (the
//! library as kept in `vendor/wtransport` has the fixes), and the connection lived on outside
//! every count. Past a ceiling on what QUIC holds a new connection is refused; and one
//! address opening and closing connections as fast as it can, each lingering in QUIC's count
//! while it closes, can't fill that ceiling and shut everyone else out. Nor can packets that
//! only name an address shut out whoever is there.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use netkit_net::admit::{HANDSHAKE, Limits, QUIC_HEADROOM};
use netkit_net::bot::Bot;
use netkit_net::endpoint::{BIDI_STREAMS, PATH, STREAM_WINDOW, UNI_STREAMS};
use netkit_net::{Config, Server, serve};
use netkit_room::toy::Toy;
use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use wtransport::quinn;

/// Takes whatever certificate the server on this machine shows: these peers are not players.
#[derive(Debug)]
struct Anyones(Arc<CryptoProvider>);

impl ServerCertVerifier for Anyones {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// A raw QUIC peer at `ip` that speaks HTTP/3's ALPN but grants the server no unidirectional
/// streams (so its control stream and SETTINGS can never go), and keeps its line alive every
/// 200 ms.
fn stingy_peer(ip: [u8; 4]) -> anyhow::Result<quinn::Endpoint> {
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_uni_streams(0u32.into());
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    peer(ip, transport)
}

/// A raw QUIC peer at `ip` that speaks HTTP/3's ALPN, and otherwise does as `transport` says.
#[allow(deprecated)] // `ring`, as the server (`install_crypto`)
fn peer(ip: [u8; 4], transport: quinn::TransportConfig) -> anyhow::Result<quinn::Endpoint> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anyones(provider)))
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let mut client =
        quinn::ClientConfig::new(Arc::new(quinn::crypto::rustls::QuicClientConfig::try_from(tls)?));
    client.transport_config(Arc::new(transport));
    let mut endpoint = quinn::Endpoint::client(SocketAddr::from((ip, 0)))?;
    endpoint.set_default_client_config(client);
    Ok(endpoint)
}

const HERE: [u8; 4] = [127, 0, 0, 1];

async fn server(limits: Limits) -> (Server, SocketAddr) {
    let config =
        Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, limits, ..Config::default() };
    let s = serve::<Toy>(config).await.unwrap();
    let at = SocketAddr::from((HERE, s.udp));
    (s, at)
}

/// How many connections QUIC holds, once it is `want` (or `secs` have passed).
async fn held(server: &Server, want: usize, secs: f64) -> usize {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    loop {
        let now = server.connections();
        if now == want || Instant::now() > end {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_stuck_before_settings_is_let_go_at_its_deadline() -> anyhow::Result<()> {
    let (server, at) = server(Limits::default()).await;
    let peer = stingy_peer(HERE)?;
    let conn = peer.connect(at, "localhost")?.await?;
    // QUIC holds it while its handshakes may still finish...
    assert_eq!(held(&server, 1, 2.0).await, 1, "the connection isn't counted");
    // ...and past their deadline it's let go, though the peer would keep it alive for ever.
    let closed = tokio::time::timeout(HANDSHAKE + Duration::from_secs(3), conn.closed()).await;
    assert!(closed.is_ok(), "the server kept a connection that never finished its handshake");
    assert_eq!(held(&server, 0, 3.0).await, 0, "QUIC still holds it");
    assert_eq!(server.counts().get("handshakes_timed_out"), Some(1), "and it is counted as what it was");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn past_the_ceiling_on_what_quic_holds_a_connection_is_refused() -> anyhow::Result<()> {
    // QUIC may hold two connections in all, this machine's too (the passes would take more).
    let (server, at) = server(Limits { connections: 8, quic_connections: 2, ..Limits::default() }).await;
    let cert = server.cert.clone();
    let peers = [stingy_peer(HERE)?, stingy_peer(HERE)?];
    let _one = peers[0].connect(at, "localhost")?.await?;
    // Under it, a player comes in and plays.
    let player = Bot::<Toy>::join("127.0.0.1", server.udp, cert.as_deref(), "").await?;
    assert_eq!(held(&server, 2, 2.0).await, 2);
    // At it, nobody does: not a peer that would only sit there, and not a player either.
    let refused = tokio::time::timeout(Duration::from_secs(3), peers[1].connect(at, "localhost")?).await?;
    assert!(refused.is_err(), "a connection past the ceiling got in");
    assert!(Bot::<Toy>::join("127.0.0.1", server.udp, cert.as_deref(), "").await.is_err());
    assert!(server.counts().get("refused_quic_full") >= Some(2), "each refused is counted, by why");
    // One goes, and there is room again.
    drop(player);
    held(&server, 1, 10.0).await;
    assert!(Bot::<Toy>::join("127.0.0.1", server.udp, cert.as_deref(), "").await.is_ok());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_opening_and_closing_cant_shut_the_others_out() -> anyhow::Result<()> {
    // Four connections in all, two an address, this machine counted as any other address.
    let limits = Limits {
        connections: 4,
        quic_connections: 4 * QUIC_HEADROOM,
        per_address: 2,
        loopback_excepted: false,
        ..Limits::default()
    };
    let (server, at) = server(limits).await;
    // One address connects and closes, again and again: each connection gives its pass back at
    // once but stays in QUIC's count while it closes.
    let churner = stingy_peer([127, 0, 0, 2])?;
    let mut opened = 0;
    for _ in 0..20 {
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_secs(3), churner.connect(at, "localhost")?).await
        {
            opened += 1;
            conn.close(0u32.into(), b"again");
        }
    }
    // It was held to its share...
    assert!(opened <= 3, "it opened {opened} in a moment");
    assert!(server.connections() < 4 * QUIC_HEADROOM as usize, "QUIC's count is full of them");
    // ...so a player at another address still gets in.
    let player = Bot::<Toy>::join("127.0.0.1", server.udp, server.cert.as_deref(), "").await;
    assert!(player.is_ok(), "shut out after one address came and went {opened} times: {:?}", player.err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_opens_the_few_streams_a_player_needs_and_no_more() -> anyhow::Result<()> {
    let (_server, at) = server(Limits::default()).await;
    let conn = peer(HERE, quinn::TransportConfig::default())?.connect(at, "localhost")?.await?;
    // As many as it is let, each kept open: the server says how many that is.
    let soon = Duration::from_millis(300);
    let (mut both_ways, mut one_way) = (vec![], vec![]);
    while let Ok(Ok(s)) = tokio::time::timeout(soon, conn.open_bi()).await {
        both_ways.push(s);
        assert!(both_ways.len() <= 50, "it is let open streams without end");
    }
    while let Ok(Ok(s)) = tokio::time::timeout(soon, conn.open_uni()).await {
        one_way.push(s);
        assert!(one_way.len() <= 50, "it is let open streams without end");
    }
    assert_eq!((both_ways.len(), one_way.len()), (BIDI_STREAMS as usize, UNI_STREAMS as usize));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_player_parks_on_a_stream_nobody_reads_is_bounded() -> anyhow::Result<()> {
    let (server, _) = server(Limits::default()).await;
    // A player in their seat, by the book.
    let config = wtransport::ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_no_cert_validation()
        .build();
    let line = wtransport::Endpoint::client(config)?
        .connect(format!("https://127.0.0.1:{}/play", server.udp))
        .await?;
    let (mut tx, mut rx) = line.open_bi().await?.await?;
    let hello = format!("{{\"rules\":\"{:016x}\",\"room\":\"\"}}\n", netkit_room::rules::<Toy>());
    tx.write_all(hello.as_bytes()).await?;
    let mut answer = [0u8; 256];
    let n = rx.read(&mut answer).await?.unwrap_or(0);
    assert!(std::str::from_utf8(&answer[..n])?.contains("\"seat\""), "an honest hello is answered");
    // Then they pour a megabyte down the hello's stream, which the server has done reading. It
    // takes what one stream may hold unread, and the rest stays with whoever is sending it.
    let (mut taken, chunk) = (0usize, [0u8; 4096]);
    while taken < 1 << 20 {
        match tokio::time::timeout(Duration::from_millis(500), tx.write(&chunk)).await {
            Ok(n) => taken += n?,
            Err(_) => break,
        }
    }
    assert!(taken <= STREAM_WINDOW as usize, "the server took {taken} bytes it will never read");
    // It costs them nothing else: their line is up and the match still comes down it.
    let datagram = tokio::time::timeout(Duration::from_secs(2), line.receive_datagram()).await;
    assert!(matches!(datagram, Ok(Ok(_))), "a player lost their match for it");
    Ok(())
}

/// The first packet of a connection to a server, as some client would send it: taken off the
/// wire on its way to nobody.
async fn first_packet() -> anyhow::Result<Vec<u8>> {
    let nobody = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let client = peer(HERE, quinn::TransportConfig::default())?;
    let _dialling = client.connect(nobody.local_addr()?, "localhost")?;
    let mut packet = vec![0u8; 2048];
    let n = tokio::time::timeout(Duration::from_secs(2), nobody.recv(&mut packet)).await??;
    packet.truncate(n);
    Ok(packet)
}

/// An HTTP/3 request to open a WebTransport session at `path`, written by hand: the frame a page's
/// browser would send on a stream of its own.
fn connect_to(path: &str) -> Vec<u8> {
    // (No dynamic table; `:method CONNECT` and `:scheme https` by their places in the static one.)
    let mut fields = vec![0, 0, 0xc0 | 15, 0xc0 | 23];
    fields.extend([0x27, 2].iter().chain(b":protocol").chain(&[12]).chain(b"webtransport"));
    fields.extend([0x50, 9].iter().chain(b"localhost"));
    fields.extend([0x51, path.len() as u8].iter().chain(path.as_bytes()));
    let mut frame = vec![0x01, fields.len() as u8];
    frame.extend(fields);
    frame
}

/// A peer's own settings, on the stream they go on: none, which is enough.
const SETTINGS: [u8; 3] = [0x00, 0x04, 0x00];

/// How many bytes the server writes before it is asked anything: its settings, which a peer
/// that takes that much and no more leaves it no room to write an answer after.
async fn what_the_server_says_first(at: SocketAddr) -> anyhow::Result<u32> {
    let conn = peer(HERE, quinn::TransportConfig::default())?.connect(at, "localhost")?.await?;
    let mut said = conn.accept_uni().await?;
    let (mut n, mut buf) = (0, [0u8; 256]);
    while let Ok(Ok(Some(more))) = tokio::time::timeout(Duration::from_millis(300), said.read(&mut buf)).await
    {
        n += more as u32;
    }
    conn.close(0u32.into(), b"");
    Ok(n)
}

/// What a peer does in place of the handshakes, QUIC's and then WebTransport's: every way found
/// of leaving them undone while its line stays up.
#[derive(Clone, Copy, Debug)]
enum Stall {
    /// Sends QUIC's first packet and answers nothing the server says to it.
    NeverFinishesQuic,
    /// Opens no stream at all.
    Nothing,
    /// Opens a stream that goes both ways and writes half of a frame's header on it.
    HalfABothWays,
    /// Opens a stream that goes one way and writes half of its kind on it.
    HalfAOneWay,
    /// Sends its settings, half a header on a stream of each kind, and asks for no session.
    SettingsAndHalves,
    /// Asks for a session and never sends its settings: the request is there, and not looked at.
    AskedBeforeSettings,
    /// Asks for a session with half a header beside it, and takes no byte of the answer: the
    /// request is taken, and never answered.
    AskedAndTakesNoAnswer,
    /// The same, for a path that isn't ours.
    AskedElsewhereAndTakesNoAnswer,
}

/// How long past the handshake's deadline QUIC held a peer that did `stall` and then only kept
/// its line alive: watched for `watch` past the deadline.
async fn held_past_the_deadline(stall: Stall, watch: Duration) -> anyhow::Result<(Duration, Server)> {
    let (past, server, _) = held_past_the_deadline_of(stall, watch).await?;
    Ok((past, server))
}

/// The three ways a handshake that was not done is counted.
const UNDONE: [&str; 3] = ["handshakes_timed_out", "handshakes_wrong_path", "handshakes_failed"];

/// [`held_past_the_deadline`], and what was counted before the peer came (by a peer that only
/// listened to what the server says first, where `stall` needs to know that).
async fn held_past_the_deadline_of(
    stall: Stall,
    watch: Duration,
) -> anyhow::Result<(Duration, Server, [Option<u64>; 3])> {
    let (server, at) = server(Limits::default()).await;
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    if matches!(stall, Stall::AskedAndTakesNoAnswer | Stall::AskedElsewhereAndTakesNoAnswer) {
        let first = what_the_server_says_first(at).await?;
        assert!(first > 0, "the server said nothing first");
        assert_eq!(held(&server, 0, 3.0).await, 0, "the one that listened is still held");
        tokio::time::sleep(Duration::from_millis(300)).await;
        transport.receive_window(first.into());
    }
    let before = UNDONE.map(|c| server.counts().get(c));
    let began = Instant::now();
    // (Whatever keeps the peer's end up is kept to the end.)
    let mut kept: Vec<Box<dyn std::any::Any>> = vec![];
    if matches!(stall, Stall::NeverFinishesQuic) {
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
        silent.send_to(&first_packet().await?, at).await?;
        kept.push(Box::new(silent));
    } else {
        let conn = peer(HERE, transport)?.connect(at, "localhost")?.await?;
        // (0x40 opens a two-byte number: the stream's reader waits for the byte that never comes.)
        let (one_way, both_ways, ask) = match stall {
            Stall::NeverFinishesQuic | Stall::Nothing => (None, false, None),
            Stall::HalfABothWays => (None, true, None),
            Stall::HalfAOneWay => (Some(&[0x40][..]), false, None),
            Stall::SettingsAndHalves => (Some(&SETTINGS[..]), true, None),
            Stall::AskedBeforeSettings => (None, false, Some(PATH)),
            Stall::AskedAndTakesNoAnswer => (Some(&SETTINGS[..]), true, Some(PATH)),
            Stall::AskedElsewhereAndTakesNoAnswer => (Some(&SETTINGS[..]), true, Some("/nope")),
        };
        if let Some(first) = one_way {
            let mut tx = conn.open_uni().await?;
            tx.write_all(first).await?;
            kept.push(Box::new(tx));
            if first == SETTINGS {
                let mut half = conn.open_uni().await?;
                half.write_all(&[0x40]).await?;
                kept.push(Box::new(half));
            }
        }
        // (The request before the half header that goes both ways: the library reads one such
        // stream's first frame at a time, so behind a half one a request is never read at all,
        // which is `SettingsAndHalves`.)
        if let Some(path) = ask {
            let (mut tx, rx) = conn.open_bi().await?;
            tx.write_all(&connect_to(path)).await?;
            kept.push(Box::new((tx, rx)));
        }
        if both_ways {
            let (mut tx, rx) = conn.open_bi().await?;
            tx.write_all(&[0x40]).await?;
            kept.push(Box::new((tx, rx)));
        }
        kept.push(Box::new(conn));
    }
    assert_eq!(held(&server, 1, 2.0).await, 1, "the connection isn't counted");
    // It is held to its deadline: nothing above ended it sooner, in some other way.
    tokio::time::sleep(
        (began + HANDSHAKE - Duration::from_millis(500)).saturating_duration_since(Instant::now()),
    )
    .await;
    assert_eq!(server.connections(), 1, "{stall:?}: let go before its deadline, so not by it");
    let deadline = began + HANDSHAKE;
    while server.connections() > 0 && Instant::now() < deadline + watch {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let past = Instant::now().saturating_duration_since(deadline);
    println!(
        "{stall:?}: held {:.2} s past the deadline, {} still held",
        past.as_secs_f64(),
        server.connections()
    );
    drop(kept);
    Ok((past, server, before))
}

/// Past its deadline a handshake is nobody's: not QUIC's to hold, and counted once as what it was.
async fn let_go_at_the_deadline(stall: Stall) -> anyhow::Result<()> {
    let (past, server, before) = held_past_the_deadline_of(stall, Duration::from_secs(8)).await?;
    // A connection closed is QUIC's for three more of its probe timeouts, which is what is left
    // of one let go at the deadline: a tenth of a second here once QUIC has heard the line, and
    // three seconds of one it never heard back from, a second being its first guess.
    let closing = match stall {
        Stall::NeverFinishesQuic => Duration::from_secs(4),
        _ => Duration::from_secs(1),
    };
    assert!(past < closing, "{stall:?}: QUIC held it {past:?} past the deadline");
    assert_eq!(server.connections(), 0);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ended = [0, 1, 2].map(|c| server.counts().get(UNDONE[c]).unwrap_or(0) - before[c].unwrap_or(0));
    let as_it_was = match stall {
        Stall::AskedElsewhereAndTakesNoAnswer => [0, 1, 0],
        _ => [1, 0, 0],
    };
    assert_eq!(ended, as_it_was, "{stall:?}: counted once, as what it was");
    Ok(())
}

// Every way there is of leaving the handshakes undone, each let go at the deadline. The two
// with half a header and nothing else held 8.00 s of the 8 watched past it, each kind of
// stream, while the transport library kept a connection whose driver was dropped: its tasks
// reading a stream's header kept it, and the server is handed nothing to close it by before a
// session is asked for. The library as kept in `vendor/wtransport` closes it there.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_never_finishes_quic_is_let_go_at_its_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::NeverFinishesQuic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_opens_no_stream_is_let_go_at_its_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::Nothing).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn half_a_header_on_a_stream_both_ways_holds_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::HalfABothWays).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn half_a_header_on_a_stream_one_way_holds_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::HalfAOneWay).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handshake_left_half_done_is_counted_once() -> anyhow::Result<()> {
    let (_, server) = held_past_the_deadline(Stall::HalfABothWays, Duration::from_secs(1)).await?;
    assert_eq!(server.counts().get("handshakes_timed_out"), Some(1));
    assert_eq!(server.counts().get("handshakes_failed"), Some(0));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_and_no_request_hold_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::SettingsAndHalves).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_before_any_settings_holds_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::AskedBeforeSettings).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_whose_answer_is_never_taken_holds_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::AskedAndTakesNoAnswer).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_for_another_path_whose_answer_is_never_taken_holds_none_either() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::AskedElsewhereAndTakesNoAnswer).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_leaving_every_handshake_half_done_leaves_quic_nothing_of_them() -> anyhow::Result<()> {
    // Four connections in all and sixteen in QUIC, two an address, this machine as any other.
    let limits = Limits {
        connections: 4,
        quic_connections: 4 * QUIC_HEADROOM,
        per_address: 2,
        loopback_excepted: false,
        ..Limits::default()
    };
    let (server, at) = server(limits).await;
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    let stingy = peer([127, 0, 0, 2], transport)?;
    // One address opens all it is let, leaves half a header on each and keeps every line alive,
    // for four deadlines and a bit. A second after each one's deadline QUIC holds it no more:
    // never more than those begun since.
    let soon = HANDSHAKE + Duration::from_secs(1);
    let (mut kept, mut most, mut over, began) = (vec![], 0, 0, Instant::now());
    while began.elapsed() < HANDSHAKE * 4 + Duration::from_secs(2) {
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_secs(1), stingy.connect(at, "localhost")?).await
            && let Ok(mut tx) = conn.open_uni().await
        {
            tx.write_all(&[0x40]).await?;
            kept.push((Instant::now(), conn, tx));
        }
        let (held, young) = (server.connections(), kept.iter().filter(|k| k.0.elapsed() < soon).count());
        most = most.max(held);
        over = over.max(held.saturating_sub(young));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Every line it left is still kept up at its own end, and none is held at the server's.
    let left = held(&server, 0, soon.as_secs_f64()).await;
    let counts = server.counts();
    println!(
        "one address opened {} and left each half done, all kept alive: QUIC held {most} at most of {}, {over} at most that were begun over {soon:?} before, {left} in the end; {} handshakes out of time",
        kept.len(),
        limits.quic_connections,
        counts.get("handshakes_timed_out").unwrap_or(0),
    );
    assert!(kept.len() >= 3 * limits.per_address as usize, "it opened {} in four deadlines", kept.len());
    assert_eq!(over, 0, "QUIC held {over} of its past their deadlines");
    assert_eq!(left, 0, "QUIC holds {left} of its in the end");
    assert!(most <= limits.per_address as usize + 1, "QUIC held {most} of its at once");
    assert_eq!(counts.get("handshakes_timed_out"), Some(kept.len() as u64), "each counted as what it was");
    // Whoever else comes is seated.
    let player = Bot::<Toy>::join("127.0.0.1", server.udp, server.cert.as_deref(), "").await;
    assert!(player.is_ok(), "shut out by one address's half handshakes: {:?}", player.err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_someone_keeps_writing_on_packets_is_let_in_while_they_do() -> anyhow::Result<()> {
    // This machine as any other address, and the server's own numbers.
    let limits = Limits { loopback_excepted: false, ..Limits::default() };
    let (server, at) = server(limits).await;
    let n = |c: &str| server.counts().get(c).unwrap_or(0);
    // First packets that say they come from an address, four a second for two deadlines and
    // more, from someone who answers none of them: far faster than an address may open.
    let (began, lasts) = (Instant::now(), HANDSHAKE * 2 + Duration::from_secs(2));
    let forger = tokio::spawn(async move {
        let forger = tokio::net::UdpSocket::bind("127.0.0.3:0").await?;
        let mut sent = 0;
        while began.elapsed() < lasts {
            forger.send_to(&first_packet().await?, at).await?;
            sent += 1;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        anyhow::Ok(sent)
    });
    // Whoever is really at that address comes meanwhile, from when those packets would have
    // had its whole share until after the first of them have run out of time and been followed
    // by more: every time, they are in.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (mut tries, mut came, mut most) = (0, 0, 0);
    while began.elapsed() < lasts - Duration::from_secs(1) {
        let there = peer([127, 0, 0, 3], quinn::TransportConfig::default())?;
        tries += 1;
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_secs(1), there.connect(at, "localhost")?).await
        {
            came += 1;
            conn.close(0u32.into(), b"");
        }
        most = most.max(server.connections());
        tokio::time::sleep(Duration::from_millis(1_500)).await;
    }
    let sent = forger.await??;
    let share = limits.per_address as usize;
    println!(
        "{sent} packets naming an address in {} s, none answered, and whoever is there came {came} times of {tries} meanwhile: {} handshakes begun, {} asked to prove the address, refused {} for its share and {} for its pace; QUIC held {most} at most",
        lasts.as_secs(),
        n("connections_admitted"),
        n("connections_retried"),
        n("refused_address_share"),
        n("refused_address_pace"),
    );
    assert!(tries >= 5, "{tries} tries");
    assert_eq!(came, tries, "shut out by packets that only named its address");
    // The packets had half the share and no more, each deadline of the three they ran into; the
    // rest were asked first, and held against nobody.
    let begun = (n("connections_admitted") as usize).saturating_sub(came);
    assert!((share / 2..=3 * share / 2).contains(&begun), "{begun} handshakes begun for the packets");
    assert!(n("connections_retried") as usize >= sent - begun, "the rest were not asked first");
    assert_eq!((n("refused_address_share"), n("refused_address_pace")), (0, 0));
    // What QUIC held of them: half a share in time, and as many still closing (three probe
    // timeouts of a line it never heard back from, three seconds), and those that came.
    assert!(most <= 2 * share, "QUIC held {most}");
    assert_eq!(held(&server, 0, HANDSHAKE.as_secs_f64() + 4.0).await, 0, "and holds some in the end");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_path_that_isnt_ours_holds_no_connection_whatever_else_it_left() -> anyhow::Result<()> {
    let (server, at) = server(Limits::default()).await;
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    let conn = peer(HERE, transport)?.connect(at, "localhost")?.await?;
    // Its settings, half a header on a stream beside them, and a whole request for somewhere
    // else: answered at once, and never the library's to keep for the stream left half done.
    let mut control = conn.open_uni().await?;
    control.write_all(&SETTINGS).await?;
    let mut half = conn.open_uni().await?;
    half.write_all(&[0x40]).await?;
    let (mut ask, _answer) = conn.open_bi().await?;
    ask.write_all(&connect_to("/nope")).await?;
    let began = Instant::now();
    let left = held(&server, 0, 4.0).await;
    println!(
        "a request for a path that isn't ours, half a header beside it: QUIC holds {left} {:.2} s after",
        began.elapsed().as_secs_f64()
    );
    assert_eq!(left, 0, "QUIC still holds a connection that asked for another path");
    assert_eq!(server.counts().get("handshakes_wrong_path"), Some(1), "counted once, as what it was");
    assert_eq!(server.counts().get("handshakes_timed_out"), Some(0));
    Ok(())
}

/// A line to `server` that is `each_way` long and loses every packet `lost` says, counted each
/// way from 0: the port a page on it dials.
async fn slow_line(server: SocketAddr, each_way: Duration, lost: fn(usize) -> bool) -> anyhow::Result<u16> {
    let near = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await?);
    let far = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await?);
    far.connect(server).await?;
    let port = near.local_addr()?.port();
    tokio::spawn(async move {
        let (mut up, mut down, mut page) = (0, 0, None);
        let (mut a, mut b) = ([0u8; 2048], [0u8; 2048]);
        loop {
            let (packet, n, to_server) = tokio::select! {
                Ok((len, from)) = near.recv_from(&mut a) => { page = Some(from); up += 1; (a[..len].to_vec(), up - 1, true) }
                Ok(len) = far.recv(&mut b) => { down += 1; (b[..len].to_vec(), down - 1, false) }
                else => return,
            };
            let (near, far) = (near.clone(), far.clone());
            if !lost(n) {
                tokio::spawn(async move {
                    tokio::time::sleep(each_way).await;
                    let _ = match (to_server, page) {
                        (true, _) => far.send(&packet).await,
                        (false, Some(page)) => near.send_to(&packet, page).await,
                        (false, None) => Ok(0),
                    };
                });
            }
        }
    });
    Ok(port)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_on_a_slow_line_that_loses_is_seated_all_the_same() -> anyhow::Result<()> {
    // (This machine as any other address, so every rule at the door applies to it.)
    let (server, at) = server(Limits { loopback_excepted: false, ..Limits::default() }).await;
    // Half a second there and back, and the second and fifth packets lost each way.
    let port = slow_line(at, Duration::from_millis(250), |n| n == 1 || n == 4).await?;
    let config = wtransport::ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_no_cert_validation()
        .build();
    let began = Instant::now();
    let line =
        wtransport::Endpoint::client(config)?.connect(format!("https://127.0.0.1:{port}/play")).await?;
    let shook = began.elapsed();
    let (mut tx, mut rx) = line.open_bi().await?.await?;
    let hello = format!("{{\"rules\":\"{:016x}\",\"room\":\"\"}}\n", netkit_room::rules::<Toy>());
    tx.write_all(hello.as_bytes()).await?;
    let mut answer = [0u8; 256];
    let n = rx.read(&mut answer).await?.unwrap_or(0);
    println!(
        "500 ms there and back, two packets lost each way: handshakes done in {:.2} s, seated in {:.2} s",
        shook.as_secs_f64(),
        began.elapsed().as_secs_f64()
    );
    assert!(std::str::from_utf8(&answer[..n])?.contains("\"seat\""), "a slow line's hello was not answered");
    // It was as slow as that, and nothing was counted against it.
    assert!(shook >= Duration::from_secs(2) && shook < HANDSHAKE, "the handshakes took {shook:?}");
    let counts = server.counts();
    for never in
        ["handshakes_timed_out", "handshakes_failed", "refused_address_share", "refused_address_pace"]
    {
        assert_eq!(counts.get(never), Some(0), "{never}");
    }
    Ok(())
}
