//! The WebTransport endpoint: its socket, its certificate, and keeping that certificate good.

use std::sync::Arc;
use std::time::Duration;

use netkit_room::MAX_PARTS;
use netkit_sim::wire::MAX_DATAGRAM;
use wtransport::config::states::WantsIdentity;
use wtransport::config::{IpBindConfig, QuicTransportConfig, ServerConfigBuilder};
use wtransport::endpoint::endpoint_side::Server;
use wtransport::{Endpoint, Identity, ServerConfig};

/// Path pages ask for; anything else gets a 404.
pub const PATH: &str = "/play";

/// A CA-issued identity (e.g. Let's Encrypt's `fullchain.pem` and `privkey.pem`): browsers
/// validate it themselves, so nothing is pinned. Returns the identity and its leaf's SHA-256.
pub async fn pem_identity(
    cert: &std::path::Path,
    key: &std::path::Path,
) -> anyhow::Result<(Identity, [u8; 32])> {
    let identity = Identity::load_pemfiles(cert, key)
        .await
        .map_err(|e| anyhow::anyhow!("loading {} / {}: {e}", cert.display(), key.display()))?;
    let leaf = identity
        .certificate_chain()
        .as_slice()
        .first()
        .ok_or_else(|| anyhow::anyhow!("{}: no certificate", cert.display()))?;
    let hash = *leaf.hash().as_ref();
    Ok((identity, hash))
}

/// Self-signed ECDSA P-256 identity valid for 14 days: the constraints browsers impose on
/// `serverCertificateHashes`. Returns the identity and the certificate's SHA-256.
pub fn self_signed_identity() -> anyhow::Result<(Identity, [u8; 32])> {
    let identity = Identity::self_signed(["localhost", "127.0.0.1", "::1"])?;
    let hash = *identity.certificate_chain().as_slice()[0].hash().as_ref();
    Ok((identity, hash))
}

/// How long a self-signed certificate is used before a new one is made: well inside its 14 days,
/// so a page that pinned it a while ago still connects. A running server remakes its own on the
/// same clock ([`rotate`]): browsers refuse a pinned certificate past its 14 days, and a server
/// up for a fortnight would take no new players.
pub const KEEP_CERT: Duration = Duration::from_secs(10 * 24 * 3_600);
/// How often a running server looks at its certificate ([`rotate`]).
pub const CHECK_CERT: Duration = Duration::from_secs(3_600);

/// How old the kept self-signed certificate in `dir` is, if there is one.
fn kept_age(dir: &std::path::Path) -> Option<Duration> {
    std::fs::metadata(dir.join("self-signed.pem")).and_then(|m| m.modified()).ok()?.elapsed().ok()
}

/// A self-signed identity kept in `dir` (`self-signed.pem`, `self-signed.key`) while it's younger
/// than `keep`, so a restarted server has the hash its players' pages pinned; a new one otherwise
/// (and without a directory).
pub async fn kept_self_signed_identity(
    dir: Option<&std::path::Path>,
    keep: Duration,
) -> anyhow::Result<(Identity, [u8; 32])> {
    let Some(dir) = dir else { return self_signed_identity() };
    let (cert, key) = (dir.join("self-signed.pem"), dir.join("self-signed.key"));
    let young = kept_age(dir).is_some_and(|age| age < keep);
    if young && let Ok(kept) = pem_identity(&cert, &key).await {
        return Ok(kept);
    }
    let (identity, hash) = self_signed_identity()?;
    let stored = async {
        // The key's file is the owner's alone before anything is written to it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&key)?;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        }
        identity.private_key().store_secret_pemfile(&key).await?;
        identity.certificate_chain().store_pemfile(&cert).await
    };
    if let Err(e) = stored.await {
        tracing::warn!("keeping the self-signed certificate in {}: {e}", dir.display());
    }
    Ok((identity, hash))
}

/// Streams a player may have open towards the server at once, each way. WebTransport's session
/// is one that goes both ways and the hello another; HTTP/3 has three that go one way (its
/// control stream and QPACK's two). The rest is room to spare, and far from the library's hundred
/// of each: what a peer parks on a stream nobody reads is memory until its line goes.
pub const BIDI_STREAMS: u32 = 4;
pub const UNI_STREAMS: u32 = 8;
/// What a peer may send on one stream before it is read, and on all of them together. The
/// library's are 1.25 MB a stream and no limit at all; the most the server ever reads from a
/// player is a hello of a kilobyte.
pub const STREAM_WINDOW: u32 = 64 << 10;
pub const CONNECTION_WINDOW: u32 = 4 * STREAM_WINDOW;
/// How many ticks may wait to go out to one player, each the largest a tick can be. What waits
/// is counted in bytes ([`DATAGRAM_SEND_BUFFER`]), not in ticks: of an ordinary match's small
/// snapshots many more ticks than this fit. When a line can't carry what a room sends, the oldest
/// waiting is dropped for the newest: a snapshot is worth sending for a few ticks and worthless
/// after. The library's megabyte held minutes of them at an ordinary match's pace, each
/// delivered in its turn, late.
pub const SNAPSHOT_TICKS: usize = 4;
/// That, in bytes (13,776): every datagram a tick may have ([`MAX_PARTS`]) at its largest, with
/// the few bytes each is wrapped in and kept under.
pub const DATAGRAM_SEND_BUFFER: usize = SNAPSHOT_TICKS * MAX_PARTS * (MAX_DATAGRAM + 48);
/// Datagrams from a player that may wait to be read, in bytes: 59 of the largest there may be,
/// and of a page's inputs, each a small part of that, many times as many, read as they come. (It
/// is also the largest datagram a peer is told it may send.)
pub const DATAGRAM_RECEIVE_BUFFER: usize = 64 << 10;

// A hello fits in what a stream takes unread, a whole tick in what waits to go out, and a
// player's largest datagram in what may come in.
const _: () = assert!(crate::session::HELLO_MOST * 4 <= STREAM_WINDOW as usize);
const _: () = assert!(DATAGRAM_SEND_BUFFER >= 2 * MAX_PARTS * MAX_DATAGRAM);
const _: () = assert!(DATAGRAM_RECEIVE_BUFFER >= 16 * MAX_DATAGRAM && DATAGRAM_RECEIVE_BUFFER <= 65_536);

/// QUIC as this server uses it, each number chosen: the library's defaults are a general server's,
/// and this one reads one hello and then datagrams.
pub fn transport() -> QuicTransportConfig {
    let mut t = QuicTransportConfig::default();
    t.max_concurrent_bidi_streams(BIDI_STREAMS.into())
        .max_concurrent_uni_streams(UNI_STREAMS.into())
        .stream_receive_window(STREAM_WINDOW.into())
        .receive_window(CONNECTION_WINDOW.into())
        .send_window(u64::from(CONNECTION_WINDOW))
        .datagram_receive_buffer_size(Some(DATAGRAM_RECEIVE_BUFFER))
        .datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    t
}

/// The endpoint's configuration: its bind, its identity, its transport ([`transport`]), its
/// keep-alive and idle timeout.
fn server_config(
    bind: ServerConfigBuilder<WantsIdentity>,
    identity: Identity,
) -> anyhow::Result<ServerConfig> {
    Ok(bind
        .with_custom_transport(identity, transport())
        .keep_alive_interval(Some(Duration::from_secs(3)))
        .max_idle_timeout(Some(Duration::from_secs(10)))?
        .build())
}

/// What the server asks the kernel for, each way, on its UDP socket: every room's tick goes out
/// at once, and inputs pile up while the runtime is busy. The
/// kernel's default (about 200 KiB) drops them under load.
pub const UDP_BUFFER: usize = 8 << 20;

/// The server's UDP socket on `port`: dual-stack (`[::]`, IPv4 mapped in) or IPv4 only, with
/// [`UDP_BUFFER`] asked for each way before it binds, and what the kernel gave logged. Linux
/// clamps what it gives to `net.core.rmem_max` and `wmem_max`, and reports
/// twice what it keeps for data (its own bookkeeping's share).
pub fn bind_udp(dual: bool, port: u16) -> std::io::Result<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let (domain, at) = if dual {
        (Domain::IPV6, SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)))
    } else {
        (Domain::IPV4, SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if dual {
        socket.set_only_v6(false)?;
    }
    // Asked for; a kernel that gives less still binds, and says so below.
    let _ = socket.set_recv_buffer_size(UDP_BUFFER);
    let _ = socket.set_send_buffer_size(UDP_BUFFER);
    socket.bind(&at.into())?;
    // (The runtime's socket is non-blocking: tokio takes it as it is.)
    socket.set_nonblocking(true)?;
    let (recv, send) = (socket.recv_buffer_size().unwrap_or(0), socket.send_buffer_size().unwrap_or(0));
    if recv < UDP_BUFFER || send < UDP_BUFFER {
        tracing::warn!(
            recv,
            send,
            asked = UDP_BUFFER,
            "the kernel clamped the UDP buffers: raise net.core.rmem_max and wmem_max"
        );
    } else {
        tracing::info!(recv, send, "UDP buffers");
    }
    Ok(socket.into())
}

/// Binds dual-stack when the host has IPv6, IPv4-only otherwise (e.g. containers without IPv6),
/// on a socket of our own ([`bind_udp`]). Returns the endpoint and the bind it took, for a
/// certificate reloaded later (a reload keeps the socket: its bind is only named).
pub fn make_endpoint(port: u16, identity: Identity) -> anyhow::Result<(Endpoint<Server>, IpBindConfig)> {
    let dual = bind_udp(true, port).and_then(|socket| {
        let config =
            server_config(ServerConfig::builder().with_bind_socket(socket), identity.clone_identity())
                .map_err(std::io::Error::other)?;
        Endpoint::server(config)
    });
    match dual {
        Ok(endpoint) => Ok((endpoint, IpBindConfig::InAddrAnyDual)),
        Err(e) => {
            tracing::info!("dual-stack bind failed ({e}); using IPv4 only");
            let socket = bind_udp(false, port)?;
            Ok((
                Endpoint::server(server_config(ServerConfig::builder().with_bind_socket(socket), identity)?)?,
                IpBindConfig::InAddrAnyV4,
            ))
        }
    }
}

/// Where a server's identity comes from, for a certificate remade or renewed while it runs.
#[derive(Clone, Debug)]
pub enum TlsSource {
    /// Self-signed, kept in `dir` when there is one; remade once it's `keep` old.
    SelfSigned { dir: Option<std::path::PathBuf>, keep: Duration },
    /// A CA-issued certificate and key (PEM), read again every check: a renewed file (Let's
    /// Encrypt's, every two months) is taken up without a restart.
    Pem { cert: std::path::PathBuf, key: std::path::PathBuf },
}

/// The certificate's hash as `netkit.json` gives it (hex; none when it's CA-issued, nothing to pin),
/// shared with the HTTP side, which reads it on every request.
pub type CertHash = Arc<std::sync::RwLock<Option<String>>>;

/// A reload asked for (SIGHUP, as a certbot hook sends): the certificate is read again now, not at
/// the next check.
pub type Reload = Arc<tokio::sync::Notify>;

/// Keeps the endpoint's certificate good while the server runs: every `check`, a self-signed
/// certificate older than its `keep` is remade and kept, and a CA-issued one is read again and
/// taken up if its file changed; and at once when a reload is asked for (a self-signed one is
/// remade whatever its age). Connections
/// already open keep going (the new configuration is for the handshakes after it); a page dials
/// with the hash it fetches fresh each time.
#[allow(clippy::too_many_arguments)]
pub async fn rotate(
    endpoint: Arc<Endpoint<Server>>,
    source: TlsSource,
    bind: IpBindConfig,
    port: u16,
    check: Duration,
    mut current: [u8; 32],
    hash: CertHash,
    reload: Reload,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    // Without a directory a self-signed certificate has no file to date: its age is counted here.
    let mut made = std::time::Instant::now();
    loop {
        let asked = tokio::select! {
            _ = tokio::time::sleep(check) => false,
            _ = reload.notified() => true,
            _ = shutdown.changed() => return,
        };
        let fresh = match &source {
            TlsSource::SelfSigned { dir, keep } => {
                let age = dir.as_deref().and_then(kept_age).unwrap_or_else(|| made.elapsed());
                if age < *keep && !asked {
                    continue;
                }
                // Asked for, a kept one is remade whatever its age.
                let keep = if asked { Duration::ZERO } else { *keep };
                match kept_self_signed_identity(dir.as_deref(), keep).await {
                    Ok(id) => id,
                    Err(e) => {
                        tracing::warn!("remaking the self-signed certificate: {e}");
                        continue;
                    }
                }
            }
            TlsSource::Pem { cert, key } => match pem_identity(cert, key).await {
                Ok((id, h)) if h != current => (id, h),
                Ok(_) => {
                    if asked {
                        tracing::info!("the certificate was read again: the same one");
                    }
                    continue;
                }
                Err(e) => {
                    tracing::warn!("reading the certificate again: {e}");
                    continue;
                }
            },
        };
        let (identity, new_hash) = fresh;
        let config = match server_config(ServerConfig::builder().with_bind_config(bind, port), identity) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("the new certificate's configuration: {e}");
                continue;
            }
        };
        if let Err(e) = endpoint.reload_config(config, false) {
            tracing::warn!("taking up the new certificate: {e}");
            continue;
        }
        current = new_hash;
        made = std::time::Instant::now();
        if let Ok(mut h) = hash.write()
            && h.is_some()
        {
            *h = Some(crate::hex(&new_hash));
        }
        tracing::info!(
            "the certificate was {}",
            match source {
                TlsSource::SelfSigned { .. } => "remade (self-signed)",
                TlsSource::Pem { .. } => "read again and taken up",
            }
        );
    }
}

#[cfg(test)]
mod tests {
    use wtransport::ClientConfig;

    use super::*;

    #[test]
    fn what_may_wait_is_as_many_bytes_as_is_said() {
        assert_eq!(DATAGRAM_SEND_BUFFER, 13_776);
        assert_eq!(DATAGRAM_SEND_BUFFER / (MAX_DATAGRAM + 48), SNAPSHOT_TICKS * MAX_PARTS);
        assert_eq!(DATAGRAM_RECEIVE_BUFFER / MAX_DATAGRAM, 59);
    }

    /// A server's end of a connection from this machine, with the page's end kept open.
    async fn a_line() -> (wtransport::Connection, wtransport::Connection) {
        crate::install_crypto();
        let (identity, _) = self_signed_identity().unwrap();
        let (door, _) = make_endpoint(0, identity).unwrap();
        let port = door.local_addr().unwrap().port();
        let page = ClientConfig::builder()
            .with_bind_config(IpBindConfig::InAddrAnyV4)
            .with_no_cert_validation()
            .build();
        let page = Endpoint::client(page).unwrap();
        let (theirs, ours) = tokio::join!(page.connect(format!("https://127.0.0.1:{port}{PATH}")), async {
            door.accept().await.await.unwrap().accept().await.unwrap()
        });
        (ours, theirs.unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_waits_to_go_out_to_a_player_is_a_few_ticks_and_sending_never_waits() {
        let (line, _page) = a_line().await;
        let quic = line.quic_connection();
        // What QUIC itself says it will hold for this player: ours, not the library's megabyte.
        // (Less what it keeps for its own count of one datagram.)
        let room = quic.datagram_send_buffer_space();
        assert!((DATAGRAM_SEND_BUFFER - 64..=DATAGRAM_SEND_BUFFER).contains(&room), "{room}");
        // Far more than a line carries at once, as a room does when the line has slowed: sending
        // never waits, never fails, and never holds more than those few ticks.
        let tick = [0u8; MAX_DATAGRAM];
        for _ in 0..400 * MAX_PARTS {
            line.send_datagram(tick).unwrap();
            assert!(quic.datagram_send_buffer_space() <= DATAGRAM_SEND_BUFFER);
        }
    }
}
