//! A room's salt over real sockets: each player is told what the room says of it as they sit,
//! and so is anyone who asks how the server is doing; the salt itself is in nothing the server
//! says while the match is played (a file anyone may fetch, the answer to a hello, a datagram,
//! a word on a player's stream, a line of the log), and is on the match's tape, where it is
//! what was said of it.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use netkit_net::bot::Bot;
use netkit_net::{Config, Server, commitment, serve};
use netkit_room::tape::{End, replay};
use netkit_room::toy::{Toy, wander};
use netkit_sim::Salt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::field::{Field, Visit};
use tracing::span;

static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// A log that keeps every line the kit writes, each field of it.
struct Kept;

struct Line<'a>(&'a mut Vec<u8>);

impl Visit for Line<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.extend_from_slice(format!("{}={value:?} ", field.name()).as_bytes());
    }
}

impl tracing::Subscriber for Kept {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
        m.target().starts_with("netkit")
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Line(&mut LOG.lock().unwrap()));
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// A file of the server's, as anyone may fetch it: every byte of the answer.
async fn get(server: &Server, file: &str) -> Vec<u8> {
    let mut s = tokio::net::TcpStream::connect(server.http).await.unwrap();
    s.write_all(format!("GET /{file} HTTP/1.0\r\nHost: here\r\n\r\n").as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    s.read_to_end(&mut bytes).await.unwrap();
    bytes
}

fn json(answer: &[u8]) -> serde_json::Value {
    serde_json::from_str(String::from_utf8_lossy(answer).split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_salt_is_committed_to_as_its_room_opens_and_is_in_nothing_said_while_it_is_played() {
    tracing::subscriber::set_global_default(Kept).unwrap();
    let dir: PathBuf = std::env::temp_dir().join(format!("netkit-salt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        hold: Some(Duration::from_secs(5)),
        tapes: Some(dir.clone()),
        ..Config::default()
    };
    let server = serve::<Toy>(config).await.unwrap();
    let join = |room: &'static str| Bot::<Toy>::join("127.0.0.1", server.udp, server.cert.as_deref(), room);
    let (mut a, mut b, mut c) =
        (join("").await.unwrap(), join("").await.unwrap(), join("ours").await.unwrap());
    // Two in one room are told the same of its salt, a third in another something else: 64
    // hex digits each.
    assert_eq!(a.commit, b.commit);
    assert_ne!(a.commit, c.commit);
    assert!(a.commit.len() == 64 && c.commit.len() == 64);
    // All a seat is sent is kept: the answer to its hello as it came, and from here every
    // datagram and every word on its stream.
    for bot in [&mut a, &mut b, &mut c] {
        assert!(bot.answer.contains(&bot.commit));
        bot.kept = Some(Vec::new());
    }
    let mut said = vec![get(&server, "netkit.json").await];
    // Played until each seat has been sent a fair amount, not for a set time: a loaded machine
    // gives these three less of a second than an idle one.
    let until = Instant::now() + Duration::from_secs(20);
    let mut rounds = 0;
    let mut enough = false;
    while rounds < 5 || (!enough && Instant::now() < until) {
        for bot in [&mut a, &mut b, &mut c] {
            let seat = bot.seat;
            bot.play(Duration::from_millis(100), |b| wander(b.client.ticks().1, seat)).await.unwrap();
        }
        said.push(get(&server, "status.json").await);
        rounds += 1;
        enough = [&a, &b, &c].iter().all(|bot| bot.kept.as_ref().is_some_and(|k| k.len() > 1_000));
    }
    // Anyone who asks is told the same: the room that is named by its name, and the one
    // asked for by its code, unnamed. And nothing is told yet.
    let status = json(said.last().unwrap());
    let commits: Vec<&str> =
        status["rooms"].as_array().unwrap().iter().map(|r| r["salt_commit"].as_str().unwrap()).collect();
    assert!(commits.len() == 2 && commits.contains(&&*a.commit) && commits.contains(&&*c.commit));
    assert_eq!(status["revealed"].as_array().map(Vec::len), Some(0));
    let files = said.len();
    for bot in [&mut a, &mut b, &mut c] {
        let sent = bot.kept.take().unwrap();
        assert!(sent.len() > 1_000, "{} bytes of datagrams", sent.len());
        said.extend([bot.answer.clone().into_bytes(), sent]);
    }

    // The server goes, and each match is a file with its salt in it.
    drop((a, b, c, server));
    let tapes = || -> Vec<PathBuf> { std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect() };
    let whole =
        |all: &[PathBuf]| all.len() == 2 && all.iter().all(|p| p.extension().is_some_and(|e| e == "tape"));
    let end = Instant::now() + Duration::from_secs(5);
    while !whole(&tapes()) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(whole(&tapes()), "{:?}", tapes());
    let mut theirs = vec![];
    for at in tapes() {
        let tape = std::fs::read(&at).unwrap();
        assert_eq!(replay::<Toy>(&tape).unwrap().end, End::Finished);
        let salt = netkit_room::tape::salt(&tape).unwrap().bytes();
        let hex: String = salt.iter().map(|b| format!("{b:02x}")).collect();
        theirs.push(commitment(&Salt::new(salt)));
        // Nothing said while it was played has it, in hex or as it is: not four bytes of it.
        assert_ne!(salt, [0; 16]);
        let log = LOG.lock().unwrap().clone();
        assert!(!log.is_empty());
        for (n, word) in said.iter().chain([&log]).enumerate() {
            let has = |part: &[u8]| word.windows(part.len()).any(|w| w == part);
            assert!(!hex.as_bytes().windows(8).any(has), "said {n} (the log is last)");
            assert!(!salt.windows(4).any(has), "said {n} (the log is last)");
        }
    }
    // And each salt is the one its room committed to before a roll was made by it.
    theirs.sort();
    let mut told = [commits[0].to_string(), commits[1].to_string()];
    told.sort();
    assert_eq!(theirs, told);
    let bytes = |of: &[Vec<u8>]| of.iter().map(Vec::len).sum::<usize>();
    println!(
        "{files} files fetched ({} bytes), 3 answers to a hello and all 3 seats were sent after \
         ({} bytes), {} bytes of log, and neither salt in them",
        bytes(&said[..files]),
        bytes(&said[files..]),
        LOG.lock().unwrap().len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
