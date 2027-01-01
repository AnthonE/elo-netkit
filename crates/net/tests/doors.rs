//! What QUIC really holds, over real sockets. A peer that finishes QUIC's handshake but grants
//! the server no stream to write on, so that its SETTINGS can never go, is let go once the
//! handshake's deadline passes, however long it keeps its line alive: that was the transport
//! library's leak (the revision `Cargo.toml` pins has the fix), and the connection lived on
//! outside every count. Past a ceiling on what QUIC holds a new connection is refused; and one
//! address opening and closing connections as fast as it can, each lingering in QUIC's count
//! while it closes, can't fill that ceiling and shut everyone else out.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use netkit_net::admit::{HANDSHAKE, Limits, QUIC_HEADROOM};
use netkit_net::bot::Bot;
use netkit_net::endpoint::{BIDI_STREAMS, STREAM_WINDOW, UNI_STREAMS};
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

/// What a peer does once QUIC is up, in place of WebTransport's handshake.
#[derive(Clone, Copy, Debug)]
enum Stall {
    /// Opens no stream at all.
    Nothing,
    /// Opens a stream that goes both ways and writes half of a frame's header on it.
    HalfABothWays,
    /// Opens a stream that goes one way and writes half of its kind on it.
    HalfAOneWay,
}

/// How long past the handshake's deadline QUIC held a peer that finished QUIC, did `stall` and
/// then only kept its line alive: watched for `watch` past the deadline.
async fn held_past_the_deadline(stall: Stall, watch: Duration) -> anyhow::Result<(Duration, Server)> {
    let (server, at) = server(Limits::default()).await;
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    let began = Instant::now();
    let conn = peer(HERE, transport)?.connect(at, "localhost")?.await?;
    // (0x40 opens a two-byte number: the stream's reader waits for the byte that never comes.)
    let _kept: (Option<quinn::SendStream>, Option<quinn::RecvStream>) = match stall {
        Stall::Nothing => (None, None),
        Stall::HalfABothWays => {
            let (mut tx, rx) = conn.open_bi().await?;
            tx.write_all(&[0x40]).await?;
            (Some(tx), Some(rx))
        }
        Stall::HalfAOneWay => {
            let mut tx = conn.open_uni().await?;
            tx.write_all(&[0x40]).await?;
            (Some(tx), None)
        }
    };
    assert_eq!(held(&server, 1, 2.0).await, 1, "the connection isn't counted");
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
    Ok((past, server))
}

/// Past its deadline a handshake is nobody's: not QUIC's to hold, and counted once as what it was.
async fn let_go_at_the_deadline(stall: Stall) -> anyhow::Result<()> {
    let (past, server) = held_past_the_deadline(stall, Duration::from_secs(8)).await?;
    assert!(past < Duration::from_secs(1), "{stall:?}: QUIC held it {past:?} past the deadline");
    assert_eq!(server.connections(), 0);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.counts().get("handshakes_timed_out"), Some(1), "counted once, as what it was");
    assert_eq!(server.counts().get("handshakes_failed"), Some(0));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_opens_no_stream_is_let_go_at_its_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::Nothing).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handshake_left_half_done_is_counted_once() -> anyhow::Result<()> {
    let (_, server) = held_past_the_deadline(Stall::HalfABothWays, Duration::from_secs(1)).await?;
    assert_eq!(server.counts().get("handshakes_timed_out"), Some(1));
    assert_eq!(server.counts().get("handshakes_failed"), Some(0));
    Ok(())
}

// The two below fail, and are ignored until the transport library closes a connection whose
// driver was dropped: its tasks reading a stream's header keep the connection, the server is
// handed nothing to close it by before a session is asked for, and the peer's pings (or the
// server's own) keep it from idling out. Held 8.00 s of the 8 watched past the deadline, each
// kind of stream; with that close in the library, 0.09 s. Until then `admit`'s last rule bounds
// what one address can leave (`an_address_leaving_handshakes_half_done_cant_fill_quic`).

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "the transport library keeps the connection: held 8 s of 8 past the deadline"]
async fn half_a_header_on_a_stream_both_ways_holds_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::HalfABothWays).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "the transport library keeps the connection: held 8 s of 8 past the deadline"]
async fn half_a_header_on_a_stream_one_way_holds_no_connection_past_the_deadline() -> anyhow::Result<()> {
    let_go_at_the_deadline(Stall::HalfAOneWay).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_leaving_handshakes_half_done_cant_fill_quic() -> anyhow::Result<()> {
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
    // for four deadlines and a bit.
    let (mut kept, mut most, began) = (vec![], 0, Instant::now());
    while began.elapsed() < HANDSHAKE * 4 + Duration::from_secs(2) {
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_secs(1), stingy.connect(at, "localhost")?).await
            && let Ok(mut tx) = conn.open_uni().await
        {
            tx.write_all(&[0x40]).await?;
            kept.push((conn, tx));
        }
        most = most.max(server.connections());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let refused = server.counts().get("refused_address_stalled").unwrap_or(0);
    println!(
        "one address opened {} and left each half done: QUIC held {most} at most of {}, {} now; refused for it {refused}",
        kept.len(),
        limits.quic_connections,
        server.connections(),
    );
    // What it left is a server's worth and three times its own share at most, not the ceiling...
    assert!(most <= (limits.connections + 3 * limits.per_address) as usize, "QUIC held {most} of its");
    assert!(refused > 0, "and it was refused as what it is");
    // ...and whoever else comes is seated.
    let player = Bot::<Toy>::join("127.0.0.1", server.udp, server.cert.as_deref(), "").await;
    assert!(player.is_ok(), "shut out by one address's half handshakes: {:?}", player.err());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_someone_only_wrote_on_packets_is_let_in_all_the_same() -> anyhow::Result<()> {
    let limits = Limits {
        connections: 4,
        quic_connections: 4 * QUIC_HEADROOM,
        per_address: 2,
        loopback_excepted: false,
        ..Limits::default()
    };
    let (server, at) = server(limits).await;
    let stalled = || server.counts().get("refused_address_stalled").unwrap_or(0);
    // One address makes the pile, and is refused for it.
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    let stingy = peer([127, 0, 0, 2], transport)?;
    let (mut kept, began) = (vec![], Instant::now());
    while stalled() == 0 {
        assert!(began.elapsed() < Duration::from_secs(60), "no pile was made");
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_secs(1), stingy.connect(at, "localhost")?).await
            && let Ok(mut tx) = conn.open_uni().await
        {
            tx.write_all(&[0x40]).await?;
            kept.push((conn, tx));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Then an address's share of first packets that say they come from someone else, who
    // answers none of them; and time enough for a handshake begun for them to run out.
    let (was, retried) = (stalled(), server.counts().get("connections_retried").unwrap_or(0));
    let forger = tokio::net::UdpSocket::bind("127.0.0.3:0").await?;
    for _ in 0..limits.per_address {
        forger.send_to(&first_packet().await?, at).await?;
    }
    tokio::time::sleep(HANDSHAKE + Duration::from_secs(1)).await;
    drop(forger);
    let retried = server.counts().get("connections_retried").unwrap_or(0) - retried;
    // Whoever is really at that address comes in.
    let there = peer([127, 0, 0, 3], quinn::TransportConfig::default())?;
    let came = tokio::time::timeout(Duration::from_secs(3), there.connect(at, "localhost")?).await;
    println!(
        "{} packets naming an address, none answered: sent a Retry {retried}, then its own came {}; refused for them {}",
        limits.per_address,
        if matches!(came, Ok(Ok(_))) { "in" } else { "to nothing" },
        stalled() - was,
    );
    assert!(matches!(came, Ok(Ok(_))), "refused for handshakes it never began: {came:?}");
    assert_eq!(stalled(), was, "and counted as having left them");
    Ok(())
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_path_that_isnt_ours_holds_no_connection_whatever_else_it_left() -> anyhow::Result<()> {
    let (server, at) = server(Limits::default()).await;
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
    let conn = peer(HERE, transport)?.connect(at, "localhost")?.await?;
    // Its settings, half a header on a stream beside them, and a whole request for somewhere
    // else: answered at once, and never the library's to keep for the stream left half done.
    let mut control = conn.open_uni().await?;
    control.write_all(&[0x00, 0x04, 0x00]).await?;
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
        ["handshakes_timed_out", "handshakes_failed", "refused_address_stalled", "refused_address_pace"]
    {
        assert_eq!(counts.get(never), Some(0), "{never}");
    }
    Ok(())
}
