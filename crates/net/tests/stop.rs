//! A server asked to stop, as an operator's tools ask: a real process and a real signal, SIGTERM
//! (systemd, Docker, `kill`) as Ctrl-C's SIGINT. It stops seating at once and says so to whoever
//! asks; everyone playing is told, on the stream a page can read, and plays on for the grace;
//! then each is told why their line is closed, and the process ends cleanly. Asked twice, it
//! does not wait; with nobody in, or no grace, it never did.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use netkit_net::bot::Bot;
use netkit_net::{Config, run};
use netkit_room::toy::Toy;

const SERVES: &str = "NETKIT_TEST_SERVES";

/// Not a test of its own: the server the tests below start, as this same program run again, with
/// the grace (ms) they ask for.
#[test]
fn the_server_the_others_stop() {
    let Ok(grace) = std::env::var(SERVES) else { return };
    let config = Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        bots: false,
        grace: Duration::from_millis(grace.parse().unwrap()),
        ..Config::default()
    };
    // (Each on a line of its own, whatever the test harness has written on this one.)
    run::<Toy>(config, |s| println!("\nup {} {}", s.udp, s.cert.clone().unwrap())).unwrap();
    println!("\nstopped of its own accord");
}

/// The server's process, not left behind by a test that fails.
struct Child {
    process: std::process::Child,
    said: Box<dyn Iterator<Item = String>>,
    udp: u16,
    cert: String,
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Child {
    fn serving(grace: Duration) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["the_server_the_others_stop", "--exact", "--nocapture"])
            .env(SERVES, grace.as_millis().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(process.stdout.take().unwrap()).lines().map(Result::unwrap);
        let up = said.find(|l| l.starts_with("up ")).expect("it never came up");
        let (udp, cert) = up[3..].split_once(' ').unwrap();
        let (udp, cert) = (udp.parse::<u16>().unwrap(), cert.to_string());
        Self { process, said: Box::new(said), udp, cert }
    }

    fn asked(&self, signal: &str) -> Instant {
        let kill = Command::new("kill").args([signal, &self.process.id().to_string()]).status().unwrap();
        assert!(kill.success());
        Instant::now()
    }

    async fn join(&self) -> anyhow::Result<Bot<Toy>> {
        Bot::<Toy>::join("127.0.0.1", self.udp, Some(&self.cert), "").await
    }

    /// The process ends as one that meant to.
    fn ended(mut self, signal: &str) {
        let rest: Vec<String> = self.said.by_ref().collect();
        let status = self.process.wait().unwrap();
        assert!(status.success(), "{signal}: it ended {status}");
        assert!(rest.iter().any(|l| l == "stopped of its own accord"), "{signal}: {rest:?}");
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

/// With no grace, as it always stopped: at once. What is new is how the player learns why: by a
/// goodbye on their stream, which a page can read, and not only by the reason the connection is
/// closed with, which a browser shows nobody.
fn asked_to_stop_by(signal: &str) {
    let server = Child::serving(Duration::ZERO);
    let (player, ended, took) = runtime().block_on(async {
        let mut player = server.join().await.unwrap();
        // They play a while, and nothing ends it.
        player.play(Duration::from_millis(500), |_| Default::default()).await.unwrap();
        assert!(player.client.ticks().0 > 5, "the match never reached them");
        assert_eq!((player.stopping, &player.bye), (None, &None));
        let asked = server.asked(signal);
        let ended = player.play(Duration::from_secs(8), |_| Default::default()).await;
        let took = asked.elapsed();
        // Nobody new is seated by a server on its way out.
        assert!(server.join().await.is_err());
        (player, ended, took)
    });
    let why = ended.err().map(|e| e.to_string()).unwrap_or_else(|| "nothing: the match went on".into());
    assert_eq!(why, "the server is stopping", "{signal}");
    assert_eq!(
        player.bye,
        Some(("stopping".into(), "the server is stopping".into())),
        "{signal}: no goodbye"
    );
    assert!(took < Duration::from_secs(2), "{signal}: they learnt {took:?} later, from the silence");
    server.ended(signal);
}

#[test]
fn sigterm_stops_it_and_its_players_are_told_in_words_a_page_can_read() {
    asked_to_stop_by("-TERM");
}

#[test]
fn ctrl_c_stops_it_the_same_way() {
    asked_to_stop_by("-INT");
}

#[test]
fn with_a_grace_the_match_goes_on_for_it_told_and_with_nobody_new_seated() {
    let grace = Duration::from_secs(3);
    let server = Child::serving(grace);
    let (ended, took) = runtime().block_on(async {
        let mut player = server.join().await.unwrap();
        player.play(Duration::from_millis(500), |_| Default::default()).await.unwrap();
        let asked = server.asked("-TERM");
        // They are told at once, and how long there is; and the match is not ended for it.
        player.play(Duration::from_millis(600), |_| Default::default()).await.unwrap();
        assert_eq!((player.stopping, &player.bye), (Some(3), &None), "told of the stop at once");
        // Nobody new is seated, and whoever asks is told why in words: not left to time out.
        let began = Instant::now();
        let refused = server.join().await.err().expect("someone was seated by a server that is stopping");
        assert_eq!(refused.to_string(), "the server is stopping: try again in a moment");
        assert!(began.elapsed() < Duration::from_secs(1));
        // The match goes on all the while: snapshots keep coming, a second and more in.
        let before = player.client.ticks().0;
        player.play(Duration::from_millis(1_200), |_| Default::default()).await.unwrap();
        let ticks = player.client.ticks().0 - before;
        assert!(ticks > 25, "{ticks} ticks in 1.2 s of the grace: the match stopped early");
        // Then it ends, with the reason said to them.
        let ended = player.play(Duration::from_secs(8), |_| Default::default()).await;
        assert_eq!(player.bye, Some(("stopping".into(), "the server is stopping".into())));
        (ended, asked.elapsed())
    });
    assert_eq!(ended.err().map(|e| e.to_string()).as_deref(), Some("the server is stopping"));
    assert!(took >= grace, "the match was ended {took:?} into a grace of {grace:?}");
    assert!(took < grace + Duration::from_secs(2), "it went on {took:?}, past the grace");
    server.ended("-TERM");
}

#[test]
fn asked_a_second_time_it_stops_there_and_then() {
    let server = Child::serving(Duration::from_secs(30));
    let took = runtime().block_on(async {
        let mut player = server.join().await.unwrap();
        player.play(Duration::from_millis(300), |_| Default::default()).await.unwrap();
        let asked = server.asked("-INT");
        player.play(Duration::from_millis(500), |_| Default::default()).await.unwrap();
        assert_eq!((player.stopping, &player.bye), (Some(30), &None));
        server.asked("-INT");
        // Told why all the same.
        let ended = player.play(Duration::from_secs(8), |_| Default::default()).await;
        assert_eq!(ended.err().map(|e| e.to_string()).as_deref(), Some("the server is stopping"));
        assert!(player.bye.is_some());
        asked.elapsed()
    });
    assert!(took < Duration::from_secs(3), "the second ask was kept waiting: {took:?}");
    server.ended("-INT twice");
}

#[test]
fn a_grace_is_for_players_and_ends_with_the_last_of_them() {
    // Nobody in: there is nobody to wait for.
    let server = Child::serving(Duration::from_secs(30));
    let asked = server.asked("-TERM");
    server.ended("-TERM, empty");
    assert!(asked.elapsed() < Duration::from_secs(2), "it waited {:?} for nobody", asked.elapsed());
    // One in, who goes a moment into the grace: it does not wait out the rest.
    let server = Child::serving(Duration::from_secs(30));
    let asked = runtime().block_on(async {
        let mut player = server.join().await.unwrap();
        player.play(Duration::from_millis(300), |_| Default::default()).await.unwrap();
        let asked = server.asked("-TERM");
        player.play(Duration::from_millis(400), |_| Default::default()).await.unwrap();
        assert_eq!(player.stopping, Some(30));
        player.leave().await;
        asked
    });
    server.ended("-TERM, everyone gone");
    assert!(asked.elapsed() < Duration::from_secs(4), "it waited {:?} for nobody", asked.elapsed());
}

/// The twin of the above: a player on a line that is only slow to answer is told and kept like
/// any other. Nothing about stopping ends a match before its time for what a line does.
#[test]
fn a_player_who_says_nothing_through_the_grace_is_kept_to_its_end() {
    let grace = Duration::from_secs(2);
    let server = Child::serving(grace);
    runtime().block_on(async {
        let mut player = server.join().await.unwrap();
        player.play(Duration::from_millis(300), |_| Default::default()).await.unwrap();
        let asked = server.asked("-TERM");
        // Not a word from them (no input, no ack) for most of the grace: their line stays up.
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let before = player.client.ticks().0;
        player.play(Duration::from_millis(300), |_| Default::default()).await.unwrap();
        assert!(player.client.ticks().0 > before, "the match was ended under a quiet player");
        assert_eq!((player.stopping, &player.bye), (Some(2), &None));
        let ended = player.play(Duration::from_secs(8), |_| Default::default()).await;
        assert!(ended.is_err() && player.bye.is_some());
        assert!(asked.elapsed() >= grace, "ended {:?} into a grace of {grace:?}", asked.elapsed());
    });
    server.ended("-TERM");
}
