//! A server asked to stop, as an operator's tools ask: a real process and a real signal. It
//! stops seating, every player is told why their line closed, and it ends cleanly, for SIGTERM
//! (systemd, Docker, `kill`) as for Ctrl-C's SIGINT.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use netkit_net::bot::Bot;
use netkit_net::{Config, run};
use netkit_room::toy::Toy;

const SERVES: &str = "NETKIT_TEST_SERVES";

/// Not a test of its own: the server the tests below start, as this same program run again.
#[test]
fn the_server_the_others_stop() {
    if std::env::var_os(SERVES).is_none() {
        return;
    }
    let config = Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, ..Config::default() };
    // (Each on a line of its own, whatever the test harness has written on this one.)
    run::<Toy>(config, |s| println!("\nup {} {}", s.udp, s.cert.clone().unwrap())).unwrap();
    println!("\nstopped of its own accord");
}

/// The server's process, not left behind by a test that fails.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn asked_to_stop_by(signal: &str) {
    let mut server = Command::new(std::env::current_exe().unwrap())
        .args(["the_server_the_others_stop", "--exact", "--nocapture"])
        .env(SERVES, "1")
        .stdout(Stdio::piped())
        .spawn()
        .map(Child)
        .unwrap();
    let mut said = BufReader::new(server.0.stdout.take().unwrap()).lines().map(Result::unwrap);
    let up = said.find(|l| l.starts_with("up ")).expect("it never came up");
    let (udp, cert) = up[3..].split_once(' ').unwrap();
    let (udp, cert) = (udp.parse::<u16>().unwrap(), cert.to_string());

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (ended, took) = runtime.block_on(async {
        let mut player = Bot::<Toy>::join("127.0.0.1", udp, Some(&cert), "").await.unwrap();
        // They play a while, and nothing ends it.
        player.play(Duration::from_millis(500), |_| Default::default()).await.unwrap();
        assert!(player.client.ticks().0 > 5, "the match never reached them");
        let asked = Instant::now();
        assert!(Command::new("kill").args([signal, &server.0.id().to_string()]).status().unwrap().success());
        let ended = player.play(Duration::from_secs(8), |_| Default::default()).await;
        // Nobody new is seated by a server on its way out.
        assert!(Bot::<Toy>::join("127.0.0.1", udp, Some(&cert), "").await.is_err());
        (ended, asked.elapsed())
    });
    let why = ended.err().map(|e| e.to_string()).unwrap_or_else(|| "nothing: the match went on".into());
    assert!(why.contains("the server is stopping"), "{signal}: the player was told: {why}");
    assert!(took < Duration::from_secs(3), "{signal}: they learnt {took:?} later, from the silence");
    // And the process ends as one that meant to.
    let rest: Vec<String> = said.collect();
    let status = server.0.wait().unwrap();
    assert!(status.success(), "{signal}: it ended {status}");
    assert!(rest.iter().any(|l| l == "stopped of its own accord"), "{signal}: {rest:?}");
}

#[test]
fn sigterm_stops_it_and_its_players_are_told() {
    asked_to_stop_by("-TERM");
}

#[test]
fn ctrl_c_stops_it_the_same_way() {
    asked_to_stop_by("-INT");
}
