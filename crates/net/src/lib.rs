//! The server: [`serve`] a game and people can play it. It listens for players on UDP
//! (WebTransport) and serves the page and two small JSON files over HTTP:
//!
//! - `/netkit.json`: where to connect, and which rules it plays by. `web/netkit.js` reads it.
//! - `/status.json`: how many are playing. The Elo Pros store and launcher read it, and so can you.

#![forbid(unsafe_code)]

pub mod admit;
pub mod bot;
pub mod endpoint;
mod rooms;
mod session;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use admit::{Admission, Limits, Verdict};
use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::routing::get;
use axum::{Json, Router};
use endpoint::{CertHash, TlsSource};
use netkit_sim::Game;
use rooms::Rooms;
use serde_json::{Value, json};
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

#[derive(Clone, Debug)]
pub struct Config {
    /// Where the page is served. Put a proxy with a certificate in front of it for the public:
    /// browsers only play online from `https` (or this machine).
    pub http: SocketAddr,
    /// The UDP port players connect to. Open it in the firewall.
    pub udp: u16,
    /// What address pages connect to, if not the one the page came from.
    pub host: Option<String>,
    /// The page's folder.
    pub page: Option<PathBuf>,
    /// A certificate and its key (PEM). Without them the server makes its own and pages pin it.
    pub tls: Option<(PathBuf, PathBuf)>,
    /// Where a certificate it makes is kept, so a restart has the same one.
    pub keep: Option<PathBuf>,
    pub rooms: usize,
    /// Whether bots play the empty seats.
    pub bots: bool,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http: SocketAddr::from(([127, 0, 0, 1], 8080)),
            udp: 4433,
            host: None,
            page: None,
            tls: None,
            keep: None,
            rooms: 16,
            bots: true,
            limits: Limits::default(),
        }
    }
}

/// A server that is up. Drop it and it stops.
pub struct Server {
    pub http: SocketAddr,
    pub udp: u16,
    /// Its own certificate's hash, as pages are given it.
    pub cert: Option<String>,
    door: Door,
    stop: tokio::sync::watch::Sender<bool>,
}

type Door = Arc<wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>>;

impl Server {
    /// Connections QUIC holds now: players, handshakes, and those still closing.
    pub fn connections(&self) -> usize {
        self.door.open_connections()
    }

    /// Stops taking players and closes every line.
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

struct Site<G: Game> {
    rooms: Arc<Rooms<G>>,
    door: Door,
    cert: CertHash,
    udp: u16,
    host: Option<String>,
}

/// Starts a server. It runs until [`Server`] is dropped.
pub async fn serve<G: Game>(config: Config) -> anyhow::Result<Server> {
    install_crypto();
    let source = match &config.tls {
        Some((cert, key)) => TlsSource::Pem { cert: cert.clone(), key: key.clone() },
        None => TlsSource::SelfSigned { dir: config.keep.clone(), keep: endpoint::KEEP_CERT },
    };
    let (identity, hash) = match &source {
        TlsSource::Pem { cert, key } => endpoint::pem_identity(cert, key).await?,
        TlsSource::SelfSigned { dir, keep } => {
            if let Some(d) = dir {
                std::fs::create_dir_all(d)?;
            }
            endpoint::kept_self_signed_identity(dir.as_deref(), *keep).await?
        }
    };
    let (door, bind) = endpoint::make_endpoint(config.udp, identity)?;
    let door = Arc::new(door);
    let udp = door.local_addr()?.port();
    let cert: CertHash = Arc::new(std::sync::RwLock::new(config.tls.is_none().then(|| hex(&hash))));
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let reload = Arc::new(tokio::sync::Notify::new());
    #[cfg(unix)]
    {
        let reload = reload.clone();
        let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
        let mut stopped = stopped.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = hup.recv() => reload.notify_one(),
                    _ = stopped.changed() => return,
                }
            }
        });
    }
    tokio::spawn(endpoint::rotate(
        door.clone(),
        source,
        bind,
        udp,
        endpoint::CHECK_CERT,
        hash,
        cert.clone(),
        reload,
        stopped.clone(),
    ));

    let rooms = Arc::new(Rooms::<G>::new(config.rooms.max(1), config.bots, config.limits));
    tokio::spawn(take_players(door.clone(), rooms.clone(), Admission::new(config.limits), stopped.clone()));

    let pinned = cert.read().ok().and_then(|c| c.clone());
    let site = Arc::new(Site { rooms, door: door.clone(), cert, udp, host: config.host });
    let mut app = Router::new()
        .route("/netkit.json", get(netkit_json::<G>))
        .route("/status.json", get(status_json::<G>))
        // A page on another site (an itch.io build, your own domain) may ask these two.
        .layer(CorsLayer::new().allow_origin(tower_http::cors::Any))
        .with_state(site);
    if let Some(page) = &config.page {
        app = app.fallback_service(ServeDir::new(page));
    }
    // Ask each time whether a file changed: a new build is never half an old one.
    let app = app.layer(SetResponseHeaderLayer::if_not_present(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    ));
    let listener = tokio::net::TcpListener::bind(config.http).await?;
    let http = listener.local_addr()?;
    let mut until = stopped;
    tokio::spawn(async move {
        let done = async move {
            let _ = until.changed().await;
        };
        if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(done).await {
            tracing::error!("the page's server stopped: {e}");
        }
    });
    Ok(Server { http, udp, cert: pinned, door, stop })
}

/// Takes connections as `admission` allows, each to its session, until the server stops.
///
/// What QUIC really holds is counted apart from the admission's passes: a connection whose task
/// gave its pass back but which lives on (one still closing, for three probe timeouts; or a driver
/// stuck in its handshake, as wtransport's was before the revision `Cargo.toml` pins) still counts
/// against [`Limits::quic_connections`], so nothing a peer does piles connections up unseen.
async fn take_players<G: Game>(
    door: Door,
    rooms: Arc<Rooms<G>>,
    admission: Arc<Admission>,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let ceiling = admission.limits().quic_connections as usize;
    loop {
        let incoming = tokio::select! {
            i = door.accept() => i,
            _ = stopped.changed() => break,
        };
        if door.open_connections() >= ceiling {
            incoming.refuse();
            continue;
        }
        let mut pass =
            match admission.admit(incoming.remote_address().ip(), incoming.remote_address_validated()) {
                Verdict::Admit(pass) => pass,
                Verdict::Retry => {
                    incoming.retry();
                    continue;
                }
                Verdict::Refuse(_) => {
                    incoming.refuse();
                    continue;
                }
            };
        let rooms = rooms.clone();
        tokio::spawn(async move {
            let shake = async {
                let request = incoming.await?;
                if request.path() != endpoint::PATH {
                    request.not_found().await;
                    anyhow::bail!("not a path of ours");
                }
                anyhow::Ok(request.accept().await?)
            };
            match tokio::time::timeout(admit::HANDSHAKE, shake).await {
                Ok(Ok(line)) => {
                    pass.established();
                    if let Err(e) = session::run(line, &rooms).await {
                        tracing::debug!("a player's line ended: {e}");
                    }
                }
                Ok(Err(e)) => tracing::debug!("a handshake failed: {e}"),
                Err(_) => tracing::debug!("a handshake took too long"),
            }
            drop(pass);
        });
    }
    door.close(0u32.into(), b"the server is stopping");
}

async fn netkit_json<G: Game>(State(s): State<Arc<Site<G>>>) -> Json<Value> {
    let cert = s.cert.read().ok().and_then(|c| c.clone());
    Json(json!({ "game": G::NAME, "rules": s.rooms.rules(), "port": s.udp, "host": s.host, "cert": cert }))
}

async fn status_json<G: Game>(State(s): State<Arc<Site<G>>>) -> Json<Value> {
    let rooms = s.rooms.list();
    let people = |r: &rooms::Handle| r.gauge.people.load(Ordering::Relaxed);
    Json(json!({
        "players": rooms.iter().map(people).sum::<usize>(),
        "max_players": s.rooms.seats(),
        // What QUIC holds: players, handshakes under way, and connections still closing.
        "connections": s.door.open_connections(),
        // A room asked for by its code is its players' business: it is counted and not named.
        "rooms": rooms.iter().map(|r| json!({
            "room": (!r.private).then_some(&r.code),
            "players": people(r),
            "ticks": r.gauge.ticks.load(Ordering::Relaxed),
            "late": r.gauge.late.load(Ordering::Relaxed),
            "longest_us": r.gauge.longest_us.load(Ordering::Relaxed),
            "bytes_out": r.gauge.bytes_out.load(Ordering::Relaxed),
        })).collect::<Vec<_>>(),
    }))
}

/// Runs `serve` until it is asked to stop: Ctrl-C, or SIGTERM, which is how systemd, Docker and
/// `kill` ask. Either way it stops seating players and closes every line with its reason, so a
/// page learns at once what a deploy would otherwise leave it ten seconds of silence to work out.
pub fn run<G: Game>(config: Config, up: impl FnOnce(&Server)) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let server = serve::<G>(config).await?;
        // Listened for before anyone is told it is up: whoever hears that may ask it to stop.
        let asked = asked_to_stop()?;
        up(&server);
        asked.await;
        server.stop();
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    })
}

/// Done when the process is asked to stop. The signals are taken from when this is called, not
/// from when it is waited on.
fn asked_to_stop() -> std::io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    Ok(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    })
}

/// `ring` rather than rustls' newer default, which wants CMake (and NASM on Windows) to build.
#[allow(deprecated)]
pub(crate) fn install_crypto() {
    // The second time in one process it says so, and that's fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
