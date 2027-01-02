//! A room's salt: what the game rolls by it is the same whenever the match is played again with
//! it, another match with any other, and no bit of it is in anything a seat is sent.

use netkit_client::Client;
use netkit_room::Room;
use netkit_room::tape::{End, Refused, replay};
use netkit_room::toy::{HALF, Me, Pick, Picked, Push, ROCKS, SEATS, Thing, Toy, wander};
use netkit_sim::{Events, Game, Salt, View};

/// The rocks that lie still in the toy, here moved one every ten ticks to somewhere rolled by
/// the salt: everyone is shown where each lies, and nobody where the next will. With `LEAKS`
/// it also does what no game should, and sends every player 32 bits of its salt.
struct Hoard<const LEAKS: bool> {
    toy: Toy,
    salt: Salt,
    t: u32,
}

/// The one thing rolled here ([`Salt::draw`]'s `what`).
const ROCK: u32 = 1;
const EVERY: u32 = 10;
/// The first rock that lies still.
const STILL: usize = 6;

impl<const LEAKS: bool> Game for Hoard<LEAKS> {
    const NAME: &'static str = "hoard";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Self { toy: Toy::new(seed), salt: Salt::default(), t: 0 }
    }
    fn salted(&mut self, salt: Salt) {
        self.salt = salt;
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.toy.step(inputs, events);
        self.t += 1;
        if self.t.is_multiple_of(EVERY) {
            let k = STILL + (self.t / EVERY) as usize % (ROCKS - STILL);
            let mut dice = self.salt.dice(self.t, ROCK, k as u32);
            (self.toy.rocks[k].x, self.toy.rocks[k].y) =
                (dice.between(-HALF, HALF), dice.between(-HALF, HALF));
            events.all(Picked { seat: 0, what: k as u32 });
        }
    }
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        self.toy.view(seat, see);
        for (k, r) in self.toy.rocks.iter().enumerate().skip(STILL) {
            see.put(SEATS + k, r);
        }
    }
    fn me(&self, seat: usize) -> Me {
        let me = self.toy.me(seat);
        let b = self.salt.bytes();
        if LEAKS { Me { x: f32::from_bits(u32::from_le_bytes([b[0], b[1], b[2], b[3]])), ..me } } else { me }
    }
    fn predict(me: &mut Me, i: &Push) {
        Toy::predict(me, i);
    }
    fn hash(&self) -> u64 {
        self.toy.hash()
    }
}

/// What a match came to, and every datagram its room sent: the tick, the seat, the bytes.
struct Sent {
    datagrams: Vec<(u32, usize, Vec<u8>)>,
    rocks: Vec<(f32, f32)>,
    hash: u64,
    tape: Vec<u8>,
}

/// Thirty seconds of six people who wander and answer, written down.
fn play<const LEAKS: bool>(seed: u64, salt: Salt) -> Sent {
    let mut room = Room::<Hoard<LEAKS>>::salted(seed, salt, false, true);
    let seats: Vec<usize> = (0..6).map(|_| room.join().unwrap()).collect();
    let mut clients: Vec<Client<Hoard<LEAKS>>> = seats.iter().map(|_| Client::new()).collect();
    let (mut datagrams, mut tape, mut now) = (vec![], vec![], 1.0);
    for n in 0..900 {
        room.step();
        tape.extend_from_slice(room.tape());
        room.took(usize::MAX);
        let from = datagrams.len();
        room.send((now * 1e6) as u64, &mut |seat, b| datagrams.push((n + 1, seat, b.to_vec())));
        now += 1.0 / 30.0;
        for (_, seat, b) in &datagrams[from..] {
            clients[*seat].receive(b, now).unwrap();
        }
        for (seat, c) in seats.iter().zip(&mut clients) {
            let mut buf = [0; 1200];
            if c.update(now, wander(n, *seat)) {
                let len = c.packet(now, &mut buf).unwrap();
                room.receive(*seat, &buf[..len], (now * 1e6) as u64).unwrap();
            }
        }
    }
    room.end();
    tape.extend_from_slice(room.tape());
    let rocks = room.game().toy.rocks.iter().map(|r| (r.x, r.y)).collect();
    Sent { datagrams, rocks, hash: room.game().hash(), tape }
}

const SALT: Salt = Salt::new(*b"\x9e\x37\x79\xb9\x7f\x4a\x7c\x15\xf3\x9c\xc0\x60\x5c\xed\xc8\x34");
const OTHER: Salt = Salt::new(*b"\x9e\x37\x79\xb9\x7f\x4a\x7c\x15\xf3\x9c\xc0\x60\x5c\xed\xc8\x35");

/// How many times any 32 bits in a row of `salt`, wherever they begin, are found in a row in a
/// datagram, wherever they begin there: records are packed by the bit, lowest first.
fn found(salt: Salt, sent: &Sent) -> usize {
    let whole = u128::from_le_bytes(salt.bytes());
    let mut runs: Vec<u32> = (0..=96).map(|k| (whole >> k) as u32).collect();
    runs.sort_unstable();
    let mut n = 0;
    for (_, _, bytes) in &sent.datagrams {
        let mut window = 0u64;
        for (k, byte) in bytes.iter().enumerate() {
            window = window >> 8 | u64::from(*byte) << 56;
            if k >= 7 {
                n += (0..8).filter(|s| runs.binary_search(&((window >> s) as u32)).is_ok()).count();
            }
        }
    }
    n
}

#[test]
fn no_run_of_the_salts_bits_is_in_anything_a_seat_is_sent() {
    let sent = play::<false>(7, SALT);
    let bytes: usize = sent.datagrams.iter().map(|d| d.2.len()).sum();
    assert!(sent.datagrams.len() >= 900 * 6 && bytes > 100_000, "{bytes} bytes");
    assert_eq!(found(SALT, &sent), 0);
    // And the look finds what is there: the same game with 32 bits of the salt in each
    // player's own state. (Any 32 of its bits in a row are looked for at every bit of every
    // datagram: among this many, one would be there by chance in a match in thirty or so,
    // and in this match none is.)
    let leaky = found(SALT, &play::<true>(7, SALT));
    println!(
        "{} datagrams, {bytes} bytes: no 32 bits of the salt in a row, and {leaky} times in a game's that sends them",
        sent.datagrams.len()
    );
    assert!(leaky >= 6);
}

#[test]
fn the_same_seed_with_another_salt_shows_the_same_until_the_first_hidden_roll_and_another_after() {
    let (a, b) = (play::<false>(7, SALT), play::<false>(7, OTHER));
    // Before anything is rolled by the salt, every byte to every seat is the same: what is
    // made from the seed and the inputs is all there is to see.
    let until = |sent: &Sent, tick: u32| -> Vec<_> {
        sent.datagrams.iter().filter(|d| d.0 < tick).map(|d| (d.1, d.2.clone())).collect()
    };
    assert!(until(&a, EVERY).len() >= 6 * (EVERY as usize - 1));
    assert_eq!(until(&a, EVERY), until(&b, EVERY));
    assert_ne!(until(&a, EVERY + 1), until(&b, EVERY + 1), "the first roll shows at once, and is another");
    // What rolls by no salt ends where it did, and each rock the salt placed lies elsewhere:
    // a salt one bit apart is another match.
    assert_eq!(a.rocks[..STILL], b.rocks[..STILL]);
    let apart = (STILL..ROCKS).filter(|&k| a.rocks[k] != b.rocks[k]).count();
    assert_eq!(apart, ROCKS - STILL);
    // No nearer either: the rolls of one salt say nothing of where another's fall. (Two
    // places in a square this wide are 52 apart on average.)
    let far = (STILL..ROCKS).map(|k| (a.rocks[k].0 - b.rocks[k].0).hypot(a.rocks[k].1 - b.rocks[k].1));
    let mean = far.sum::<f32>() / (ROCKS - STILL) as f32;
    println!("{apart} of {apart} rocks lie elsewhere under a salt one bit apart, {mean:.1} apart on average");
    assert!((40.0..65.0).contains(&mean), "{mean}");
    assert_ne!(a.hash, b.hash);
}

#[test]
fn the_same_seed_salt_and_inputs_are_the_same_match_and_its_tape_plays_again() {
    let (a, b) = (play::<false>(7, SALT), play::<false>(7, SALT));
    assert!(a.datagrams == b.datagrams && a.hash == b.hash && a.tape == b.tape);
    let again = replay::<Hoard<false>>(&a.tape).expect("the same match");
    assert_eq!((again.ticks, again.end), (900, End::Finished));
    // The tape is where the salt is, whole, and a tape with any other is another match by the
    // first second a roll shows in.
    assert!(netkit_room::tape::salt(&a.tape) == Some(SALT) && netkit_room::tape::salt(b"NKTP").is_none());
    let at = a.tape.windows(16).position(|w| w == SALT.bytes()).expect("the salt is on its tape");
    for bit in 0..128 {
        let mut other = a.tape.clone();
        other[at + bit / 8] ^= 1 << (bit % 8);
        assert_eq!(replay::<Hoard<false>>(&other), Err(Refused::Differs { tick: 30, same: 0 }), "bit {bit}");
    }
}
