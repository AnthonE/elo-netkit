//! A room allocates nothing after it is made: a step is the same work every time, and a server full
//! of them never waits on the heap.

use netkit_alloc::{CountingAlloc, count};
use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{Pick, Picked, Push, Toy, wander};
use netkit_sim::{Events, Game, Salt, View};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

#[test]
fn a_step_and_its_datagrams_allocate_nothing() {
    // The match is written down as it goes, and what is written taken away: that is in the count.
    let mut room = Room::<Toy>::taped(3, true);
    let seats: Vec<usize> = (0..6).map(|_| room.join().unwrap()).collect();
    // One of them is on a line of small datagrams, and sent the match in more of them.
    assert!(room.limit(seats[4], 60));
    let mut clients: Vec<Client<Toy>> = seats.iter().map(|_| Client::new()).collect();
    let mut mail = [(0usize, [0u8; 1200], 0usize); 32];
    let mut now = 1.0;
    let (mut block, mut taped) = ([0u8; 1024], 0);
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
            if n % 30 == 0 {
                let len = room.tape().len().min(block.len());
                block[..len].copy_from_slice(&room.tape()[..len]);
                room.took(len);
                taped += len;
            }
        });
        assert_eq!(heap, 0, "tick {n}");
        now += 1.0 / 30.0;
        for (seat, b, len) in &mail[..k] {
            assert!(*seat != seats[4] || *len <= 60);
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
    assert!(taped > 900 && room.stats().tape_broken == 0, "{taped} bytes of tape");
    assert!((150..=225).contains(&room.stats().ticks_held), "{}", room.stats().ticks_held);
}

/// The toy, telling everyone forty things a tick, each rolled by the room's salt, and a player
/// who missed some one thing again.
struct Chatty(Toy, Salt, u32);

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
        Chatty(Toy::new(seed), Salt::default(), 0)
    }
    fn salted(&mut self, salt: Salt) {
        self.1 = salt;
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
        self.2 += 1;
        for k in 0..40 {
            let what = if k % 2 == 0 {
                self.1.draw(self.2, 1, k) as u32
            } else {
                self.1.dice(self.2, 2, k).next_u32()
            };
            events.all(Picked { seat: 0, what: what >> 16 });
        }
    }
    fn retell(&self, seat: usize, events: &mut Events<Picked>) {
        events.to(seat, Picked { seat: 1, what: self.0.picks });
    }
    fn view(&self, seat: usize, see: &mut View<'_, Self::Entity>) {
        self.0.view(seat, see);
        // A rock once shown is shown from then on: what a seat was shown is asked here too.
        if see.was(Toy::SEATS) {
            see.put(Toy::SEATS, &self.0.rocks[0]);
        }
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
    let mut room = Room::<Chatty>::salted(3, Salt::new([0x5a; 16]), false, false);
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

#[test]
fn a_page_out_of_view_and_back_allocates_nothing() {
    let mut room = Room::<Chatty>::salted(3, Salt::new([0x5a; 16]), false, false);
    let seat = room.join().unwrap();
    let mut c = Client::<Chatty>::new();
    let mut mail = [([0u8; 1200], 0usize); 4];
    let (mut now, mut heard, mut missed, mut drawn) = (1.0, 0, 0, 0);
    for n in 0..900 {
        let mut k = 0;
        room.step();
        room.send((now * 1e6) as u64, &mut |_, b| {
            mail[k].0[..b.len()].copy_from_slice(b);
            mail[k].1 = b.len();
            k += 1;
        });
        now += 1.0 / 30.0;
        // Out of view from the 150th tick to the 700th: no frames, and it answers for what comes
        // until it holds as many events as it may, then holds the server's as many again.
        let hidden = (150..700).contains(&n);
        let mut buf = [0; 1200];
        let (len, heap) = count(|| {
            for (b, len) in &mail[..k] {
                c.receive(&b[..*len], now).unwrap();
            }
            if hidden {
                return c.ack(now, &mut buf);
            }
            while let Some(e) = c.heard(now) {
                match e {
                    netkit_client::Heard::Event(_) => heard += 1,
                    netkit_client::Heard::Missed(n) => missed += n,
                }
            }
            // What a frame draws: the player and the things, as they are at its moment.
            drawn += c.things(now).count() + usize::from(c.me(now).is_some());
            c.update(now, wander(n, seat)).then(|| c.packet(now, &mut buf).unwrap())
        });
        assert_eq!(heap, 0, "tick {n}");
        if let Some(len) = len {
            room.receive(seat, &buf[..len], (now * 1e6) as u64).unwrap();
        }
    }
    // (All it held was heard at its first frame back: two thousand, and word of the rest.)
    assert!(heard > 2_000 && missed > 10_000, "{heard} {missed}");
    assert!(drawn > 300, "{drawn}");
}
