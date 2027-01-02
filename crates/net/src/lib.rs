//! The server: [`serve`] a game and people can play it. It listens for players on UDP
//! (WebTransport) and serves the page and two small JSON files over HTTP:
//!
//! - `/netkit.json`: where to connect, and which rules it plays by. `web/netkit.js` reads it.
//! - `/status.json`: how many are playing. The Elo Pros store and launcher read it, and so can you.
//!   It also says how the server is doing: every drop, refusal and ending counted by its cause
//!   ([`counts`]), each room's ticks and how long they take, and any room that has stalled. The
//!   log gets a `status:` line every ten seconds in which any of it moved.
//!
//! Asked to stop ([`run`]: SIGTERM, or Ctrl-C), it seats nobody new, tells whoever is playing,
//! lets their matches go on for [`Config::grace`], and then tells each line why it is closed, in
//! words a page can read.

#![forbid(unsafe_code)]

pub mod admit;
pub mod bot;
pub mod counts;
pub mod endpoint;
mod rooms;
mod session;
mod tapes;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use admit::{Admission, Limits, Refusal, Verdict};
use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::routing::get;
use axum::{Json, Router};
use counts::{Counts, Reading, up};
use endpoint::{CertHash, TlsSource};
use netkit_sim::Game;
pub use rooms::commitment;
use rooms::{Rooms, Tide};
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
    /// How often the log is given a `status:` line, if anything moved since the last
    /// ([`counts::line`]).
    pub journal: Duration,
    /// How long matches go on once [`run`] is asked to stop, if anyone is playing. Nobody new is
    /// seated meanwhile, and whoever is playing is told at once. Nothing: every line is told and
    /// closed there and then.
    pub grace: Duration,
    /// How long a seat is kept for a player whose line has gone, if not the game's own
    /// [`Game::HOLD_SECS`]. Nothing: a lost line is a leave.
    pub hold: Option<Duration>,
    /// The threads [`run`] gives the network: QUIC, every session, and the page's server. (Each
    /// room has a thread of its own besides.) [`serve`] makes none: it runs on the runtime it
    /// is called from.
    pub net_threads: usize,
    /// A folder every match is written down in as it is played: a tape a room, its seed and
    /// all its game was handed, to play again (`netkit_room::tape::replay`). A thread of its
    /// own writes them; no room's tick waits on it. Each holds its match's seed and its salt
    /// from the first byte: not a folder to serve. Nothing: none is kept.
    pub tapes: Option<PathBuf>,
}

/// [`Config::net_threads`], unless said. Measured with Tag on two cores of a four-core machine,
/// its players' programs on the other two: one thread does the same work in a fifth to a
/// quarter less processor time than two (35.8% of a core against 44.3% at 384 players, 45.7%
/// against 58.3% at 512), and nothing is late with either, until people arrive in numbers:
/// with a hundred joining every second beside 384 playing, a handshake's arithmetic is in the
/// way of everyone's datagrams on one thread (26 and 88 packets of input too late to use in 20
/// s, 493 with the whole server on one core) and not on two (0 and 0; 3). Four did what two
/// did for 8% more time (48.2% at 384), and as many as the machine has cores, which is
/// what the runtime takes if it is not told, was never measured past four.
pub const NET_THREADS: usize = 2;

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
            journal: Duration::from_secs(10),
            grace: Duration::from_secs(5),
            hold: None,
            net_threads: NET_THREADS,
            tapes: None,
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
    counts: Arc<Counts>,
    stop: tokio::sync::watch::Sender<bool>,
    tide: Arc<tokio::sync::watch::Sender<Tide>>,
    /// Sessions seated and playing now.
    playing: Arc<std::sync::atomic::AtomicUsize>,
    players: Box<dyn Fn() -> usize + Send + Sync>,
    /// The thread that writes matches down, if they are: done once every room has ended.
    tapes: Option<std::thread::JoinHandle<()>>,
}

type Door = Arc<wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>>;

/// The longest every session's last word can take: written, and hung up on ([`session::LINGER`]
/// for each), and a little over.
const GOODBYES: Duration = Duration::from_millis(2_500);

impl Server {
    /// Connections QUIC holds now: players, handshakes, and those still closing.
    pub fn connections(&self) -> usize {
        self.door.open_connections()
    }

    /// Everything it has counted since it started: each drop, refusal and ending, by its cause.
    pub fn counts(&self) -> &Counts {
        &self.counts
    }

    /// People in its rooms now.
    pub fn players(&self) -> usize {
        (self.players)()
    }

    /// Whether it has been asked to stop, by [`drain`](Self::drain) or [`stop`](Self::stop).
    pub fn stopping(&self) -> bool {
        *self.tide.borrow() != Tide::Up
    }

    /// Begins to stop: from now nobody new is seated (they are told why), and everyone playing
    /// is told that the server stops in `grace`. Their matches go on; [`stop`](Self::stop) ends
    /// them, when the caller sees fit ([`run`] does after `grace`, or once nobody is left).
    pub fn drain(&self, grace: Duration) {
        let secs = grace.as_secs_f64().ceil() as u32;
        self.tide.send_if_modified(|t| {
            let up = *t == Tide::Up;
            if up {
                *t = Tide::Going { secs };
            }
            up
        });
    }

    /// Stops taking players, tells every line why, and closes it.
    pub fn stop(&self) {
        self.tide.send_replace(Tide::Gone);
        let _ = self.stop.send(true);
    }

    /// Done once every player has been told and has hung up, or been hung up on: after
    /// [`stop`](Self::stop), a moment; never long, whatever a line does.
    pub async fn stopped(&self) {
        let end = tokio::time::Instant::now() + GOODBYES;
        while self.playing.load(Ordering::Acquire) > 0 && tokio::time::Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // (And for the last of it to leave this machine.)
        tokio::time::sleep(Duration::from_millis(200)).await;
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
    // A tape holds its match's salt from its first byte, and the page's folder is handed to
    // anyone who asks: with the one inside the other a match's salt could be fetched while it
    // is played. So no server starts that way.
    if let (Some(page), Some(tapes)) = (&config.page, &config.tapes) {
        // (Made first: where a folder is, by whatever path it was named, is known once it is.)
        std::fs::create_dir_all(tapes)?;
        if let (Ok(page), Ok(tapes)) = (page.canonicalize(), tapes.canonicalize()) {
            anyhow::ensure!(
                !tapes.starts_with(&page),
                "{} is inside the page's folder, {}, which is served: a tape holds its match's \
                 salt. Keep tapes somewhere else",
                tapes.display(),
                page.display()
            );
        }
    }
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

    let mut rooms = Rooms::<G>::new(config.rooms.max(1), config.bots, config.limits);
    if let Some(hold) = config.hold {
        rooms.hold = hold;
    }
    let mut writer = None;
    if let Some(dir) = &config.tapes {
        let (tapes, thread) = tapes::Tapes::start(dir, rooms.counts.clone())?;
        (rooms.tapes, writer) = (Some(tapes), Some(thread));
    }
    let rooms = Arc::new(rooms);
    tokio::spawn(take_players(door.clone(), rooms.clone(), Admission::new(config.limits), stopped.clone()));
    tokio::spawn(keep_watch(door.clone(), rooms.clone(), config.journal, stopped.clone()));
    let counts = rooms.counts.clone();
    let (tide, playing) = (rooms.tide.clone(), rooms.playing.clone());
    let players: Box<dyn Fn() -> usize + Send + Sync> = {
        let rooms = rooms.clone();
        Box::new(move || rooms.list().iter().map(|r| r.gauge.people.load(Ordering::Relaxed)).sum())
    };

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
    Ok(Server { http, udp, cert: pinned, door, counts, stop, tide, playing, players, tapes: writer })
}

/// Takes connections as `admission` allows, each to its session, until the server stops.
///
/// What QUIC really holds is counted apart from the admission's passes: a connection whose task
/// gave its pass back but which lives on (one still closing, for three probe timeouts) still
/// counts against [`Limits::quic_connections`], so nothing a peer does piles connections up
/// unseen.
async fn take_players<G: Game>(
    door: Door,
    rooms: Arc<Rooms<G>>,
    admission: Arc<Admission>,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let ceiling = admission.limits().quic_connections as usize;
    let counts = &rooms.counts.server;
    loop {
        let incoming = tokio::select! {
            i = door.accept() => i,
            _ = stopped.changed() => break,
        };
        // Whatever becomes of a connection here is counted, under why.
        let held = door.open_connections();
        if held >= ceiling {
            up(&counts.refused_quic_full);
            incoming.refuse();
            continue;
        }
        let mut pass =
            match admission.admit(incoming.remote_address().ip(), incoming.remote_address_validated()) {
                Verdict::Admit(pass) => pass,
                Verdict::Retry => {
                    up(&counts.connections_retried);
                    incoming.retry();
                    continue;
                }
                Verdict::Refuse(why) => {
                    up(match why {
                        Refusal::Full => &counts.refused_server_full,
                        Refusal::Address => &counts.refused_address_share,
                        Refusal::Pace => &counts.refused_address_pace,
                    });
                    incoming.refuse();
                    continue;
                }
            };
        up(&counts.connections_admitted);
        let rooms = rooms.clone();
        tokio::spawn(async move {
            // (Set once a path that isn't ours was asked for: that is then what became of it,
            // whether or not they are told so in time.)
            let wrong_path = std::sync::atomic::AtomicBool::new(false);
            let shake = async {
                let request = incoming.await?;
                if request.path() != endpoint::PATH {
                    wrong_path.store(true, Ordering::Relaxed);
                    // Told "not found", and dropped: closed by the library then, as kept in
                    // `vendor/wtransport`, whatever else the peer left half done.
                    request.not_found().await;
                    return Ok(None);
                }
                anyhow::Ok(Some(request.accept().await?))
            };
            // One handshake, one count: done, or under the one cause it was not.
            let shaken = tokio::time::timeout(admit::HANDSHAKE, shake).await;
            let counts = &rooms.counts.server;
            match shaken {
                Ok(Ok(Some(line))) => {
                    pass.established();
                    if let Err(e) = session::run(line, &rooms).await {
                        tracing::debug!("a player's line ended: {e}");
                    }
                }
                _ if wrong_path.load(Ordering::Relaxed) => {
                    // (Out of time before it was taken, or taken and closed: the one count.)
                    up(&counts.handshakes_wrong_path);
                    tracing::debug!("a handshake asked for a path that isn't ours");
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => {
                    up(&counts.handshakes_failed);
                    tracing::debug!("a handshake failed: {e}");
                }
                Err(_) => {
                    // (Dropped with its driver, the connection is the library's to close, and
                    // as kept in `vendor/wtransport` it does, whatever the peer left half done.)
                    up(&counts.handshakes_timed_out);
                    tracing::debug!("a handshake took too long");
                }
            }
            drop(pass);
        });
    }
    // Each session says its own goodbye, on its stream, where a page can read it; closed here
    // first, none would be heard. They are given the time that takes, and then the door closes on
    // whoever is left: lines that never said hello, and any that would not be told.
    rooms.tide.send_replace(Tide::Gone);
    let end = tokio::time::Instant::now() + GOODBYES;
    while rooms.playing.load(Ordering::Acquire) > 0 && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    door.close(0u32.into(), b"the server is stopping");
}

/// Looks at the rooms every second for one that has stalled ([`rooms::STALLED`]), and every
/// `journal` gives the log a line if anything moved ([`counts::line`]). It reads atomics and the
/// list of rooms: no room's thread waits on it.
async fn keep_watch<G: Game>(
    door: Door,
    rooms: Arc<Rooms<G>>,
    journal: Duration,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let mut second = tokio::time::interval(Duration::from_secs(1));
    let (mut was, mut at) = (reading(&door, &rooms), tokio::time::Instant::now());
    loop {
        tokio::select! {
            _ = second.tick() => {}
            _ = stopped.changed() => return,
        }
        rooms.watch();
        if at.elapsed() < journal {
            continue;
        }
        let now = reading(&door, &rooms);
        if let Some(line) = counts::line(&was, &now) {
            // To whoever is listening: a log the embedder set up, or else the terminal (and so
            // systemd's journal, or Docker's).
            if tracing::dispatcher::has_been_set() {
                tracing::info!("{line}");
            } else {
                eprintln!("{line}");
            }
        }
        (was, at) = (now, tokio::time::Instant::now());
    }
}

/// How the server is now, for the log's line.
fn reading<G: Game>(door: &Door, rooms: &Rooms<G>) -> Reading {
    let list = rooms.list();
    Reading {
        players: list.iter().map(|r| r.gauge.people.load(Ordering::Relaxed)).sum(),
        rooms: list.len(),
        stalled: list.iter().filter(|r| r.gauge.is_stalled()).count(),
        connections: door.open_connections(),
        worst_us: list.iter().map(|r| r.gauge.worst_us()).max().unwrap_or(0),
        counts: rooms.counts.read(),
    }
}

async fn netkit_json<G: Game>(State(s): State<Arc<Site<G>>>) -> Json<Value> {
    let cert = s.cert.read().ok().and_then(|c| c.clone());
    Json(json!({ "game": G::NAME, "rules": s.rooms.rules(), "port": s.udp, "host": s.host, "cert": cert }))
}

async fn status_json<G: Game>(State(s): State<Arc<Site<G>>>) -> Json<Value> {
    // (Looked at here too, so what is said is as of now and not of the last second.)
    s.rooms.watch();
    let rooms = s.rooms.list();
    let people = |r: &rooms::Handle| r.gauge.people.load(Ordering::Relaxed);
    let named = |counts: Vec<(&'static str, u64)>| -> Value {
        Value::Object(counts.into_iter().map(|(name, n)| (name.into(), n.into())).collect())
    };
    Json(json!({
        "players": rooms.iter().map(people).sum::<usize>(),
        "max_players": s.rooms.seats(),
        // Asked to stop: nobody new is seated.
        "stopping": *s.rooms.tide.borrow() != Tide::Up,
        // What QUIC holds: players, handshakes under way, and connections still closing.
        "connections": s.door.open_connections(),
        // Rooms whose threads have stopped ticking: nobody is put in one.
        "rooms_stalled": rooms.iter().filter(|r| r.gauge.is_stalled()).count(),
        // Every drop, refusal and ending since the server started, by its cause; and every
        // room's own counts summed, closed rooms' among them.
        "counts": named(s.rooms.counts.read()),
        // Rooms that have closed, the last 256 of them: what each said of its salt while it
        // was open, and the salt. (No room still open is among them.)
        "revealed": s.rooms.revealed().into_iter().map(|(commit, salt)| json!({
            "salt_commit": commit, "salt": salt,
        })).collect::<Vec<_>>(),
        // A room asked for by its code is its players' business: it is counted and not named.
        "rooms": rooms.iter().map(|r| json!({
            "room": (!r.private).then_some(&r.code),
            // What it says of its salt, as its players were told.
            "salt_commit": &*r.commit,
            "players": people(r),
            "stalled": r.gauge.is_stalled(),
            // Ticks run, those that ended past their time, and those whose own work took longer
            // than a tick lasts; the longest step since the room began, and in the last ten
            // seconds or so (µs).
            "ticks": r.gauge.counts.ticks.load(Ordering::Relaxed),
            "late": r.gauge.counts.late.load(Ordering::Relaxed),
            "overran": r.gauge.counts.overran.load(Ordering::Relaxed),
            "longest_us": r.gauge.longest_us.load(Ordering::Relaxed),
            "worst_us": r.gauge.worst_us(),
            "bytes_out": r.gauge.counts.bytes_out.load(Ordering::Relaxed),
            "counts": named(r.gauge.counts.read()),
        })).collect::<Vec<_>>(),
    }))
}

/// Runs `serve` until it is asked to stop: Ctrl-C, or SIGTERM, which is how systemd, Docker and
/// `kill` ask. From then nobody new is seated, and everyone playing is told at once. If anyone
/// is, their matches go on for [`Config::grace`] (or until they have all gone, if that is
/// sooner), and then every line is told why it is closed and closed: a page shows its player that
/// the server stopped, and not a line that was lost. Asked a second time, it stops there and
/// then; and once more, without waiting for anyone to be told.
pub fn run<G: Game>(config: Config, up: impl FnOnce(&Server)) -> anyhow::Result<()> {
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    // (Named, so that they can be told from the rooms' threads in `top -H`.)
    runtime.worker_threads(config.net_threads.max(1)).thread_name("net").enable_all();
    let runtime = runtime.build()?;
    let tapes = runtime.block_on(async {
        let grace = config.grace;
        let mut server = serve::<G>(config).await?;
        // Listened for before anyone is told it is up: whoever hears that may ask it to stop.
        let mut asked = Asked::listen()?;
        up(&server);
        asked.again().await;
        if !grace.is_zero() && server.players() > 0 {
            server.drain(grace);
            eprintln!(
                "stopping in {} s: {} playing have been told, and nobody new is seated. Ask again to stop now.",
                grace.as_secs_f64().ceil(),
                server.players()
            );
            let end = tokio::time::sleep(grace);
            tokio::pin!(end);
            let mut look = tokio::time::interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    _ = &mut end => break,
                    _ = asked.again() => break,
                    // Nobody left to wait for.
                    _ = look.tick() => if server.players() == 0 { break },
                }
            }
        }
        server.stop();
        tokio::select! {
            _ = server.stopped() => {}
            _ = asked.again() => {}
        }
        anyhow::Ok(server.tapes.take())
    })?;
    // With the server gone every room ends, and says so on its tape: the writer is given a
    // moment to put the last of them in their files.
    drop(runtime);
    if let Some(writer) = tapes {
        let end = std::time::Instant::now() + TAPES_END;
        while !writer.is_finished() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

/// How long [`run`] waits, stopping, for the matches written down to be whole in their files.
const TAPES_END: Duration = Duration::from_secs(3);

/// The signals that ask the process to stop, taken from when this is made, not from when it is
/// waited on.
struct Asked {
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
    #[cfg(unix)]
    int: tokio::signal::unix::Signal,
}

impl Asked {
    fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            #[cfg(unix)]
            term: signal(SignalKind::terminate())?,
            #[cfg(unix)]
            int: signal(SignalKind::interrupt())?,
        })
    }

    /// Done the next time the process is asked.
    async fn again(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.term.recv() => {}
            _ = self.int.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    }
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
