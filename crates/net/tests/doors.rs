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
#[allow(deprecated)] // `ring`, as the server (`install_crypto`)
fn stingy_peer(ip: [u8; 4]) -> anyhow::Result<quinn::Endpoint> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anyones(provider)))
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_uni_streams(0u32.into());
    transport.keep_alive_interval(Some(Duration::from_millis(200)));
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
