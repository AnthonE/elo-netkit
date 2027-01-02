//! A room's thread on a real server allocates nothing once its match is under way: what came in,
//! the step, and every datagram handed to QUIC on a real line, tick after tick. (`netkit-room`
//! holds the room alone to it, with no socket; this is the server's own loop and its lines.)

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use netkit_alloc::{CountingAlloc, Ops};
use netkit_net::bot::Bot;
use netkit_net::{Config, serve};
use netkit_room::toy::{Me, Pick, Picked, Push, SEATS, Thing, Walkers, wander};
use netkit_sim::{Events, Game, View, Who};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

/// Ticks a second: quick, so that thousands of datagrams go out in the seconds a test may take,
/// and under the 200 datagrams a second a session lets one player send.
const HZ: u32 = 160;
/// Ticks before the count begins (the seats taken, each line's first datagrams gone), and the
/// ticks counted.
const WARM: u32 = HZ;
const COUNTED: u32 = 3 * HZ;
const PEOPLE: usize = 8;

/// What the room's thread had done on the heap as the count began and as it ended.
static MARKS: Mutex<[Ops; 2]> = Mutex::new([Ops { allocs: 0, reallocs: 0, frees: 0 }; 2]);
static DONE: AtomicBool = AtomicBool::new(false);

/// The toy, whose step says what its thread has done on the heap: a server's room is a thread
/// no test starts, and its game is the one thing of the test's that runs on it. From one step
/// to a later one is every tick between, whole: the datagrams out, the sleep, what came in.
struct Watched {
    toy: Walkers<HZ>,
    /// The seats people sit in: the rest are the server's bots.
    people: [bool; SEATS],
    /// Ticks with everyone seated.
    ticks: u32,
}

impl Game for Watched {
    const NAME: &'static str = "watched";
    const SEATS: usize = SEATS;
    const TICK_HZ: u32 = HZ;
    const MAX_ENTITIES: usize = Walkers::<HZ>::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Watched { toy: Walkers::new(seed), people: [false; SEATS], ticks: 0 }
    }
    fn join(&mut self, seat: usize, who: Who) {
        self.people[seat] = who == Who::Person;
        self.toy.join(seat, who);
    }
    fn leave(&mut self, seat: usize) {
        self.people[seat] = false;
        self.toy.leave(seat);
    }
    fn act(&mut self, seat: usize, act: &Pick, events: &mut Events<Picked>) {
        self.toy.act(seat, act, events);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.toy.step(inputs, events);
        netkit_alloc::watch();
        self.ticks += u32::from(self.people.iter().filter(|p| **p).count() == PEOPLE);
        let mark = match self.ticks {
            t if t == WARM => 0,
            t if t == WARM + COUNTED => 1,
            _ => return,
        };
        MARKS.lock().unwrap()[mark] = netkit_alloc::so_far();
        DONE.store(mark == 1, Ordering::Release);
    }
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        self.toy.view(seat, see);
    }
    fn me(&self, seat: usize) -> Me {
        self.toy.me(seat)
    }
    fn predict(me: &mut Me, input: &Push) {
        Walkers::<HZ>::predict(me, input);
    }
    fn bot(&self, seat: usize) -> Push {
        self.toy.bot(seat)
    }
    fn hash(&self) -> u64 {
        self.toy.hash()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rooms_thread_on_a_real_server_allocates_nothing() {
    // (Its match is written down as it goes: the room's thread hands the tape on, and another
    // writes the file.)
    let tapes = std::env::temp_dir().join(format!("netkit-tapes-{}-heap", std::process::id()));
    let config = Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        bots: true,
        rooms: 1,
        tapes: Some(tapes.clone()),
        ..Config::default()
    };
    let server = serve::<Watched>(config).await.unwrap();
    let mut players = vec![];
    for seat in 0..PEOPLE {
        let mut bot =
            Bot::<Watched>::join("127.0.0.1", server.udp, server.cert.as_deref(), "heap").await.unwrap();
        players.push(tokio::spawn(async move {
            let _ = bot.play(Duration::from_secs(60), |b| wander(b.client.ticks().1, seat)).await;
        }));
    }
    let count = |name| server.counts().get(name).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while !DONE.load(Ordering::Acquire) {
        assert!(Instant::now() < end, "the room has not ticked {} times in 30 s", WARM + COUNTED);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (out, heard, bytes) = (count("datagrams_out"), count("datagrams_in"), count("bytes_out"));
    assert_eq!((count("tapes_broken"), count("tapes_failed")), (0, 0));
    let taped: u64 = std::fs::read_dir(&tapes).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).sum();
    let _ = std::fs::remove_dir_all(&tapes);
    players.iter().for_each(|p| p.abort());
    let [began, ended] = *MARKS.lock().unwrap();
    let did = ended.since(began);
    println!(
        "{COUNTED} ticks, {PEOPLE} people: {did:?}; {out} datagrams out ({bytes} bytes), {heard} in, {taped} bytes of tape in its file, since the start"
    );
    assert!(taped > u64::from(COUNTED), "{taped} bytes of tape were written");
    // It was a match: everyone was sent every tick, and heard from on most.
    let ticks = u64::from(COUNTED);
    assert!(out >= PEOPLE as u64 * ticks && heard >= PEOPLE as u64 * ticks / 2, "{out} out, {heard} in");
    assert_eq!((did.allocs, did.reallocs), (0, 0), "a room's thread allocated in {COUNTED} ticks: {did:?}");
}
