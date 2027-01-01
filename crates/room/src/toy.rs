//! The game the kit's own tests play: walkers in a square field who see only what is near. It uses
//! every part of [`Game`] and is fun for nobody. Yours goes in `game/`.

use netkit_sim::math::{cos, hypot, sin};
use netkit_sim::{Events, Game, Hasher, Pcg32, Record, View, Who, record};

pub const HALF: f32 = 50.0;
pub const SIGHT: f32 = 20.0;
const SPEED: f32 = 6.0;
pub const SEATS: usize = 16;
pub const ROCKS: usize = 60;

record! { pub struct Push { x: range(-1.0, 1.0, 8), y: range(-1.0, 1.0, 8) } }
record! { pub struct Pick { what: bits(16) } }
record! { pub struct Me { x: float, y: float, picked: bits(16) } }
record! {
    pub struct Thing {
        x: range(-50.0, 50.0, 14),
        y: range(-50.0, 50.0, 14),
        kind: bits(2),
        tag: bits(16),
    }
}
record! { pub struct Picked { seat: bits(8), what: bits(16) } }

/// The toy at `HZ` ticks a second: its walkers cover the same ground in a second at any.
pub struct Walkers<const HZ: u32> {
    pub at: [Me; SEATS],
    pub here: [bool; SEATS],
    pub rocks: [Thing; ROCKS],
    /// Every pick done, in order.
    pub picks: u32,
    t: u32,
}

/// As the kit's tests play it but where they ask how another rate does.
pub type Toy = Walkers<30>;

impl<const HZ: u32> Walkers<HZ> {
    pub fn near(&self, seat: usize, x: f32, y: f32) -> bool {
        hypot(self.at[seat].x - x, self.at[seat].y - y) < SIGHT
    }
}

impl<const HZ: u32> Game for Walkers<HZ> {
    const NAME: &'static str = "toy";
    const SEATS: usize = SEATS;
    const TICK_HZ: u32 = HZ;
    const MAX_ENTITIES: usize = SEATS + ROCKS;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        let mut r = Pcg32::new(seed, 1);
        let mut spot = || (r.between(-HALF, HALF), r.between(-HALF, HALF));
        Walkers {
            at: std::array::from_fn(|_| {
                let (x, y) = spot();
                Me { x, y, picked: 0 }
            }),
            rocks: std::array::from_fn(|k| {
                let (x, y) = spot();
                Thing { x, y, kind: 1, tag: k as u32 }
            }),
            here: [false; SEATS],
            picks: 0,
            t: 0,
        }
    }

    fn join(&mut self, seat: usize, _: Who) {
        self.here[seat] = true;
    }

    fn leave(&mut self, seat: usize) {
        self.here[seat] = false;
        // What they picked goes with them: whoever sits here next starts with nothing.
        self.at[seat].picked = 0;
    }

    fn act(&mut self, seat: usize, a: &Pick, events: &mut Events<Picked>) {
        self.at[seat].picked = a.what;
        self.picks += 1;
        events.all(Picked { seat: seat as u32, what: a.what });
    }

    fn step(&mut self, inputs: &[Push], _: &mut Events<Picked>) {
        self.t += 1;
        for (me, i) in self.at.iter_mut().zip(inputs) {
            Self::predict(me, i);
        }
        // A few rocks roll; the rest lie still and should cost nothing.
        for k in 0..6 {
            let a = self.t as f32 * 0.03 + k as f32;
            self.rocks[k].x = 30.0 * cos(a);
            self.rocks[k].y = 30.0 * sin(a);
        }
    }

    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        for (k, a) in self.at.iter().enumerate() {
            if k != seat && self.here[k] && self.near(seat, a.x, a.y) {
                see.put(k, &Thing { x: a.x, y: a.y, kind: 0, tag: a.picked });
            }
        }
        for (k, r) in self.rocks.iter().enumerate() {
            if self.near(seat, r.x, r.y) {
                see.put(SEATS + k, r);
            }
        }
    }

    fn me(&self, seat: usize) -> Me {
        self.at[seat]
    }

    fn predict(me: &mut Me, i: &Push) {
        let dt = 1.0 / HZ as f32;
        me.x = (me.x + i.x * SPEED * dt).clamp(-HALF, HALF);
        me.y = (me.y + i.y * SPEED * dt).clamp(-HALF, HALF);
    }

    fn bot(&self, seat: usize) -> Push {
        let a = (self.t / 40 + seat as u32 * 7) as f32;
        Push { x: cos(a), y: sin(a) }
    }

    fn hash(&self) -> u64 {
        let mut h = Hasher::default();
        self.at.iter().for_each(|a| {
            h.record(a);
        });
        self.rocks.iter().for_each(|r| {
            h.f32(r.x).f32(r.y);
        });
        h.u64(u64::from(self.picks)).finish()
    }
}

/// A stick that wanders, for a test's player.
pub fn wander(t: u32, seat: usize) -> Push {
    let a = (t / 25) as f32 * 1.7 + seat as f32;
    Push { x: cos(a), y: sin(a) }.crossed()
}
