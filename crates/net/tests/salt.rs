//! A room's salt over real sockets: each player is told what the room says of it as they sit,
//! and so is anyone who asks how the server is doing; the salt itself is in nothing the server
//! says while the match is played, and is on the match's tape, where it is what was said of it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use netkit_net::bot::Bot;
use netkit_net::{Config, Server, commitment, serve};
use netkit_room::tape::{End, replay};
use netkit_room::toy::{Toy, wander};
use netkit_sim::Salt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A file of the server's, as anyone may fetch it: every byte of the answer.
async fn get(server: &Server, file: &str) -> String {
    let mut s = tokio::net::TcpStream::connect(server.http).await.unwrap();
    s.write_all(format!("GET /{file} HTTP/1.0\r\nHost: here\r\n\r\n").as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    s.read_to_end(&mut bytes).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn json(answer: &str) -> serde_json::Value {
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_salt_is_committed_to_as_its_room_opens_and_is_in_nothing_said_while_it_is_played() {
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
    let mut said = vec![get(&server, "netkit.json").await];
    for _ in 0..5 {
        for bot in [&mut a, &mut b, &mut c] {
            let seat = bot.seat;
            bot.play(Duration::from_millis(100), |b| wander(b.client.ticks().1, seat)).await.unwrap();
        }
        said.push(get(&server, "status.json").await);
    }
    // Anyone who asks is told the same: the room that is named by its name, and the one
    // asked for by its code, unnamed. And nothing is told yet.
    let status = json(said.last().unwrap());
    let commits: Vec<&str> =
        status["rooms"].as_array().unwrap().iter().map(|r| r["salt_commit"].as_str().unwrap()).collect();
    assert!(commits.len() == 2 && commits.contains(&&*a.commit) && commits.contains(&&*c.commit));
    assert_eq!(status["revealed"].as_array().map(Vec::len), Some(0));
    // (What each was told as they sat, and the token that is theirs alone, which is as long.)
    said.extend([a.commit.clone(), c.commit.clone(), a.token.clone().unwrap(), c.token.clone().unwrap()]);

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
        for (n, word) in said.iter().enumerate() {
            let found = (0..=24).find(|k| word.contains(&hex[*k..*k + 8]));
            assert_eq!(found, None, "said {n}");
            assert!(!salt.windows(4).any(|w| word.as_bytes().windows(4).any(|s| s == w)), "said {n}");
        }
    }
    // And each salt is the one its room committed to before a roll was made by it.
    theirs.sort();
    let mut told = [commits[0].to_string(), commits[1].to_string()];
    told.sort();
    assert_eq!(theirs, told);
    println!(
        "{} answers, {} bytes, and neither salt in them",
        said.len(),
        said.iter().map(String::len).sum::<usize>()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
