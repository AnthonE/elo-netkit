//! The leak gate, held to its word on the toy: an honest view passes, and a view that shows too
//! much or never lets go, an event told too widely and a rule that forbids nothing each fail.

use netkit_room::leaks::{Kept, Rule, blind, gate};
use netkit_room::toy::{Me, Pick, Picked, Push, SEATS, Thing, Toy};
use netkit_sim::{Events, Game, View, Who};

/// The toy, every tenth tick telling of one walker in turn. `SHOWS`: every rock is shown to
/// everyone. `TELLS`: everyone hears of every walker, near or not. `HOLDS`: a rock that lies
/// still (all but the first six) is shown for good once it was (`see.was` with no further
/// radius), and nothing more is ever sent of it.
struct Loud<const SHOWS: bool, const TELLS: bool, const HOLDS: bool = false>(Toy, u32);

impl<const SHOWS: bool, const TELLS: bool, const HOLDS: bool> Game for Loud<SHOWS, TELLS, HOLDS> {
    const NAME: &'static str = "loud";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Loud(Toy::new(seed), 0)
    }
    fn join(&mut self, seat: usize, who: Who) {
        self.0.join(seat, who);
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
        self.1 += 1;
        if self.1.is_multiple_of(10) {
            events.all(Picked { seat: self.1 / 10 % SEATS as u32, what: self.1 });
        }
    }
    fn hears(&self, seat: usize, e: &Picked) -> Option<Picked> {
        let of = self.0.at[e.seat as usize];
        (TELLS || self.0.near(seat, of.x, of.y)).then_some(*e)
    }
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        for (k, r) in self.0.rocks.iter().enumerate() {
            if SHOWS || HOLDS && k >= 6 && see.was(SEATS + k) {
                see.put(SEATS + k, r);
            }
        }
        self.0.view(seat, see);
    }
    fn me(&self, seat: usize) -> Me {
        self.0.me(seat)
    }
    fn predict(me: &mut Me, i: &Push) {
        Toy::predict(me, i);
    }
    fn bot(&self, seat: usize) -> Push {
        self.0.bot(seat)
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

/// A seat may know of what is within its sight, by where the game has it: not by where the
/// record says it is.
struct Near;

impl<const SHOWS: bool, const TELLS: bool, const HOLDS: bool> Rule<Loud<SHOWS, TELLS, HOLDS>> for Near {
    fn thing(&self, game: &Loud<SHOWS, TELLS, HOLDS>, seat: usize, id: usize, _: &Thing) -> bool {
        let (x, y) = match id.checked_sub(SEATS) {
            Some(rock) => (game.0.rocks[rock].x, game.0.rocks[rock].y),
            None => (game.0.at[id].x, game.0.at[id].y),
        };
        game.0.near(seat, x, y)
    }
    fn event(&self, game: &Loud<SHOWS, TELLS, HOLDS>, seat: usize, e: &Picked) -> bool {
        let of = game.0.at[e.seat as usize];
        game.0.near(seat, of.x, of.y)
    }
}

#[test]
fn an_honest_view_passes_and_the_gate_says_what_was_kept() {
    let kept: Kept = gate::<Loud<false, false>>(&Near, 1..4, 600);
    println!("{kept:?}");
    assert!(kept.sent > 10_000 && kept.things > 10_000 && kept.events > 100, "{kept:?}");
}

#[test]
#[should_panic(expected = "was sent entity")]
fn a_view_that_shows_too_much_fails() {
    gate::<Loud<true, false>>(&Near, 1..2, 600);
}

/// Nothing is sent of a rock once it is shown, so only what stays on the page says so.
#[test]
#[should_panic(expected = "is still shown entity")]
fn a_view_that_never_lets_go_of_a_still_thing_fails() {
    gate::<Loud<false, false, true>>(&Near, 1..2, 600);
}

#[test]
#[should_panic(expected = "was sent the event")]
fn an_event_told_too_widely_fails() {
    gate::<Loud<false, true>>(&Near, 1..2, 600);
}

struct Anything;

impl Rule<Loud<false, false>> for Anything {
    fn thing(&self, _: &Loud<false, false>, _: usize, _: usize, _: &Thing) -> bool {
        true
    }
}

#[test]
#[should_panic(expected = "nothing was kept from anyone")]
fn a_rule_that_forbids_nothing_fails() {
    gate(&Anything, 1..2, 600);
}

struct NoPlace;

impl Rule<Loud<false, false>> for NoPlace {
    fn thing(&self, game: &Loud<false, false>, seat: usize, id: usize, e: &Thing) -> bool {
        Near.thing(game, seat, id, e)
    }
    fn me(&self, _: &Loud<false, false>, _: usize, me: &Me) -> bool {
        me.x < 0.0
    }
}

#[test]
#[should_panic(expected = "was sent its own state")]
fn a_seats_own_state_is_judged_too() {
    gate(&NoPlace, 1..2, 600);
}

/// A bot that steers by a rock it can't see, or with `ACTS` holds nothing and picks by it: the
/// toy's own looks at nothing.
struct Peeks<const ACTS: bool>(Toy);

impl<const ACTS: bool> Game for Peeks<ACTS> {
    const NAME: &'static str = "peeks";
    const SEATS: usize = SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Peeks(Toy::new(seed))
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.0.step(inputs, events);
    }
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        self.0.view(seat, see);
    }
    fn me(&self, seat: usize) -> Me {
        self.0.me(seat)
    }
    fn bot(&self, _: usize) -> Push {
        Push { x: if ACTS { 0.0 } else { self.0.rocks[59].x.signum() }, y: 0.0 }
    }
    fn bot_act(&self, _: usize) -> Option<Pick> {
        (ACTS && self.0.rocks[59].x > 0.0).then_some(Pick { what: 1 })
    }
    fn hash(&self) -> u64 {
        self.0.hash()
    }
}

/// The last rock put across the field from seat 0, out of its sight on either side.
fn rock_moved<G: Game>(seed: u64, toy: impl Fn(&mut G) -> &mut Toy) -> (G, G) {
    let (mut a, mut b) = (G::new(seed), G::new(seed));
    for (g, side) in [(&mut a, 1.0), (&mut b, -1.0)] {
        let t = toy(g);
        t.at[0].x = 0.0;
        (t.rocks[59].x, t.rocks[59].y) = (40.0 * side, t.at[0].y);
    }
    (a, b)
}

#[test]
fn a_bot_that_looks_at_nothing_hidden_is_the_same_whatever_is() {
    let (a, b) = rock_moved::<Toy>(1, |g| g);
    blind(&a, &b, 0);
}

#[test]
#[should_panic(expected = "holds something else for what it can't see")]
fn a_bot_that_looks_at_what_its_seat_cannot_see_is_found() {
    let (a, b) = rock_moved::<Peeks<false>>(1, |g| &mut g.0);
    blind(&a, &b, 0);
}

#[test]
#[should_panic(expected = "does something else for what it can't see")]
fn a_bot_that_acts_on_what_its_seat_cannot_see_is_found() {
    let (a, b) = rock_moved::<Peeks<true>>(1, |g| &mut g.0);
    blind(&a, &b, 0);
}
