//! The log is given a `status:` line each time something moved since the last: here, to a log
//! of this test's own. (With no log set up, it goes to the terminal.)

use std::sync::Mutex;
use std::time::Duration;

use netkit_net::bot::Bot;
use netkit_net::{Config, serve};
use netkit_room::toy::Toy;
use tracing::field::{Field, Visit};
use tracing::span;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A log that keeps what the server says.
struct Kept;

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl tracing::Subscriber for Kept {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
        m.target().starts_with("netkit_net")
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut m = Message(String::new());
        event.record(&mut m);
        LINES.lock().unwrap().push(m.0);
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_is_told_what_moved_and_nothing_while_nothing_does() {
    tracing::subscriber::set_global_default(Kept).unwrap();
    let status = || -> Vec<String> {
        LINES.lock().unwrap().iter().filter(|l| l.starts_with("status:")).cloned().collect()
    };
    let config = Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        bots: false,
        journal: Duration::from_secs(1),
        ..Config::default()
    };
    let s = serve::<Toy>(config).await.unwrap();
    // Nobody comes: whole windows pass, and there is nothing to say.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(status(), Vec::<String>::new(), "a line for a window in which nothing moved");
    // Someone does, and plays: the next line says so, and how the room's ticks went.
    let mut player = Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "").await.unwrap();
    player.play(Duration::from_millis(2_500), |_| Default::default()).await.unwrap();
    let said = status();
    assert!(!said.is_empty(), "nothing was said of a player who came");
    let first = &said[0];
    assert!(
        first.starts_with("status: 1 players, 1 rooms (0 stalled), 1 connections, worst tick "),
        "{first}"
    );
    for moved in [" sessions_seated +1=1", " rooms_opened +1=1", " ticks +", " datagrams_heard +"] {
        assert!(first.contains(moved), "{moved:?} is not in: {first}");
    }
    // What did not move is not in it: a line names only what happened.
    assert!(
        !first.contains("malformed") && !first.contains("refused") && !first.contains("dropped"),
        "{first}"
    );
}
