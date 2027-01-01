//! A room allocates nothing after it is made: a step is the same work every time, and a server full
//! of them never waits on the heap.

use netkit_alloc::{CountingAlloc, count};
use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{Pick, Picked, Push, Toy, wander};
use netkit_sim::{Events, Game, View};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

#[test]
fn a_step_and_its_datagrams_allocate_nothing() {
    let mut room = Room::<Toy>::new(3, true);
    let seats: Vec<usize> = (0..6).map(|_| room.join().unwrap()).collect();
    let mut clients: Vec<Client<Toy>> = seats.iter().map(|_| Client::new()).collect();
    let mut mail = [(0usize, [0u8; 1200], 0usize); 32];
    let mut now = 1.0;
    for n in 0..900 {
        let mut k = 0;
        let ((), heap) = count(|| {
            room.step();
            room.send((now * 1e6) as u64, &mut |s, b| {
                mail[k].0 = s;
                mail[k].1[..b.len()].copy_from_slice(b);
                mail[k].2 = b.len();
                k += 1;
            });
        });
        assert_eq!(heap, 0, "tick {n}");
        now += 1.0 / 30.0;
        for (seat, b, len) in &mail[..k] {
            let c = &mut clients[seats.iter().position(|s| s == seat).unwrap()];
            c.receive(&b[..*len], now).unwrap();
        }
        for (seat, c) in seats.iter().zip(&mut clients) {
            if n % 30 == 7 {
                c.act(Pick { what: n });
            }
            let held = wander(n, *seat);
            let mut buf = [0; 1200];
            if c.update(now, held) {
                // The last of them says what they have a second late for ten seconds: as one
                // whose line has more on it than it carries, who is sent one tick in four.
                let late = if *seat == seats[5] && (300..600).contains(&n) { 1.0 } else { 0.0 };
                let len = c.packet(now + late, &mut buf).unwrap();
                let (r, heap) = count(|| room.receive(*seat, &buf[..len], ((now + late) * 1e6) as u64));
                r.unwrap();
                assert_eq!(heap, 0);
            }
        }
    }
    assert!(room.game().picks > 100);
    assert!((150..=225).contains(&room.stats().ticks_held), "{}", room.stats().ticks_held);
}

/// The toy, telling everyone forty things a tick, and a player who missed some one thing again.
struct Chatty(Toy);

impl Game for Chatty {
    const NAME: &'static str = "chatty";
    const SEATS: usize = Toy::SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = <Toy as Game>::Me;
    type Entity = <Toy as Game>::Entity;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Chatty(Toy::new(seed))
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
        (0..40).for_each(|k| events.all(Picked { seat: 0, what: k }));
    }
    fn retell(&self, seat: usize, events: &mut Events<Picked>) {
        events.to(seat, Picked { seat: 1, what: self.0.picks });
    }
    fn view(&self, seat: usize, see: &mut View<'_, Self::Entity>) {
        self.0.view(seat, see);
    }
    fn me(&self, seat: usize) -> Self::Me {
        self.0.me(seat)
    }
    fn predict(me: &mut Self::Me, i: &Push) {
        Toy::predict(me, i);
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

#[test]
fn a_full_outbox_its_gap_and_what_is_told_again_allocate_nothing() {
    let mut room = Room::<Chatty>::new(3, false);
    let seats: Vec<usize> = (0..2).map(|_| room.join().unwrap()).collect();
    let mut clients: Vec<Client<Chatty>> = seats.iter().map(|_| Client::new()).collect();
    let mut mail = [(0usize, [0u8; 1200], 0usize); 8];
    let mut now = 1.0;
    for n in 0..900 {
        let mut k = 0;
        let ((), heap) = count(|| {
            room.step();
            room.send((now * 1e6) as u64, &mut |s, b| {
                mail[k].0 = s;
                mail[k].1[..b.len()].copy_from_slice(b);
                mail[k].2 = b.len();
                k += 1;
            });
        });
        assert_eq!(heap, 0, "tick {n}");
        now += 1.0 / 30.0;
        for (seat, b, len) in &mail[..k] {
            clients[seats.iter().position(|s| s == seat).unwrap()].receive(&b[..*len], now).unwrap();
        }
        for (k, (seat, c)) in seats.iter().zip(&mut clients).enumerate() {
            // The second answers nothing for ten seconds, then does again.
            let mut buf = [0; 1200];
            if (k == 0 || !(100..400).contains(&n)) && c.update(now, wander(n, *seat)) {
                let len = c.packet(now, &mut buf).unwrap();
                let (r, heap) = count(|| room.receive(*seat, &buf[..len], (now * 1e6) as u64));
                r.unwrap();
                assert_eq!(heap, 0);
            }
        }
    }
    let s = room.stats();
    assert!(s.events_dropped > 0 && s.event_gaps == 1, "{s:?}");
}
