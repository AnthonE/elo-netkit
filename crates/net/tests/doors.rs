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
