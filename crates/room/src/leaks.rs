//! A gate for a game's own tests: that nothing a seat is sent is something it may not know.
//!
//! The kit holds what is sent to what [`Game::view`] put and [`Game::hears`] let through, so a
//! view that shows too much passes every test of the kit's. Whether it shows too much is the
//! game's to say: a [`Rule`], written apart from the view, and [`gate`] plays whole matches and
//! holds every record, event and own state each seat was sent to it.
//!
//! ```text
//! struct Fair;
//! impl Rule<Mine> for Fair {
//!     fn thing(&self, game: &Mine, seat: usize, id: usize, _: &Thing) -> bool {
//!         !game.is_hidden_from(seat, id)
//!     }
//! }
//! #[test]
//! fn nobody_is_sent_what_they_may_not_know() {
//!     let kept = gate(&Fair, 1..9, 1_800);
//!     assert!(kept.things > 1_000, "{kept:?}");
//! }
//! ```
//!
//! It judges, each tick, everything a seat's page holds: what was sent that tick, and what was
//! sent before and not taken back, since a thing that lies still is sent once and a view that
//! never lets go of it shows it for good. What a player can work out from several ticks (a coin
//! that is gone says someone took it) is not seen here as such: say it in the rule as what may
//! not be shown at all (a coin a hidden player could take).

use netkit_client::{Client, Heard};
use netkit_sim::Game;

use crate::Room;

/// What a seat may know, by the game's own account of itself. Write it from the game's state
/// and not from what [`Game::view`] does, or it says nothing the view doesn't.
pub trait Rule<G: Game> {
    /// Whether `seat` may be shown entity `id` as `e`, the game being as it is.
    fn thing(&self, game: &G, seat: usize, id: usize, e: &G::Entity) -> bool;

    /// Whether `seat` may hear `e` as it is: asked of what [`Game::hears`] made of it, on the
    /// tick it happened.
    fn event(&self, _game: &G, _seat: usize, _e: &G::Event) -> bool {
        true
    }

    /// Whether `seat` may know its own state as `me`: [`Game::me`] goes to its seat whole, and
    /// what it says of everyone else (who leads, where the flag is) goes with it.
    fn me(&self, _game: &G, _seat: usize, _me: &G::Me) -> bool {
        true
    }
}

/// What [`gate`] judged, and what the rule kept from someone: proof that it had something to
/// keep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// Records, events and own states sent and judged.
    pub sent: u64,
    /// Times a seat's page was without a thing some other seat's page had, which the rule keeps
    /// from it: counted each tick.
    pub things: u64,
    /// Times a seat did not hear as it was an event another seat heard, because the rule keeps
    /// it from them.
    pub events: u64,
}

/// Plays a match of `ticks` steps for each of `seeds`, every seat held by a player who does
/// what the game's bot would, over lines that lose nothing. Each tick, everything a seat's page
/// holds is judged by `rule` against the game as it is then: every thing on it, sent that tick
/// or left there from before, the events, the seat's own state.
///
/// Panics at the first thing a page has that the rule forbids, saying which. And panics if in all of
/// it the rule kept nothing from anyone: a rule that allows everything, or matches in which
/// nothing was ever out of sight, prove nothing.
pub fn gate<G: Game>(rule: &impl Rule<G>, seeds: impl IntoIterator<Item = u64>, ticks: u32) -> Kept {
    let mut kept = Kept::default();
    for seed in seeds {
        play(rule, seed, ticks, &mut kept);
    }
    assert!(
        kept.things + kept.events > 0,
        "nothing was kept from anyone ({} things judged): the rule allows everything, or nothing was ever hidden",
        kept.sent
    );
    kept
}

fn play<G: Game>(rule: &impl Rule<G>, seed: u64, ticks: u32, kept: &mut Kept) {
    let mut room = Room::<G>::new(seed, false);
    let mut pages: Vec<Client<G>> = (0..G::SEATS).map(|_| Client::new()).collect();
    (0..G::SEATS).for_each(|k| assert_eq!(room.join(), Some(k)));
    let dt = 1.0 / f64::from(G::TICK_HZ);
    let mut now = 1.0;
    // Each thing as some page has it, and what each seat heard this tick.
    let mut things: Vec<Option<G::Entity>> = vec![None; G::MAX_ENTITIES];
    let mut heard: Vec<(usize, G::Event)> = vec![];
    let mut buf = [0; netkit_sim::wire::MAX_DATAGRAM];
    for _ in 0..ticks {
        room.step();
        room.send((now * 1e6) as u64, &mut |seat, b| {
            pages[seat].receive(b, now).expect("a page reads every datagram the room sent it");
        });
        let (tick, game) = (room.tick(), room.game());
        let at = |seat: usize| format!("seed {seed}, tick {tick}: seat {seat}");
        things.fill(None);
        heard.clear();
        for (seat, page) in pages.iter_mut().enumerate() {
            if let Some((_, me)) = page.told().filter(|t| t.0 == tick) {
                kept.sent += 1;
                assert!(rule.me(game, seat, &me), "{} was sent its own state as {me:?}", at(seat));
            }
            for (id, sent, e) in page.newest_things() {
                things[id] = Some(e);
                kept.sent += u64::from(sent == tick);
                assert!(
                    rule.thing(game, seat, id, &e),
                    "{} {} entity {id} as {e:?}",
                    at(seat),
                    if sent == tick { "was sent" } else { "is still shown" }
                );
            }
            // (As of long after: nothing waits for what is drawn to get to it.)
            while let Some(h) = page.heard(now + 1e6) {
                let Heard::Event(e) = h else {
                    panic!("{} was sent word of events it missed: the gate judges what is told", at(seat))
                };
                kept.sent += 1;
                assert!(rule.event(game, seat, &e), "{} was sent the event {e:?}", at(seat));
                heard.push((seat, e));
            }
        }
        // An event is judged on the tick it happened, so it must have gone on that tick.
        let s = room.stats();
        assert_eq!(
            (s.events_held, s.events_dropped),
            (0, 0),
            "seed {seed}, tick {tick}: more was told than a tick's datagram carries, and the gate can't judge it late"
        );
        // (Whatever is counted here is on no page of this seat's: that was judged above.)
        for seat in 0..G::SEATS {
            let known = things.iter().enumerate().filter_map(|(id, e)| Some((id, e.as_ref()?)));
            kept.things += known.filter(|(id, e)| !rule.thing(game, seat, *id, e)).count() as u64;
            let told = heard.iter().filter(|(to, _)| *to != seat);
            kept.events += told.filter(|(_, e)| !rule.event(game, seat, e)).count() as u64;
        }
        now += dt;
        for (seat, page) in pages.iter_mut().enumerate() {
            // One act at a time: the bot is asked every tick, and a player's lands a few later.
            if page.acts_waiting() == 0
                && let Some(act) = room.game().bot_act(seat)
            {
                page.act(act);
            }
            if page.update(now, room.game().bot(seat))
                && let Some(n) = page.packet(now, &mut buf)
            {
                room.receive(seat, &buf[..n], (now * 1e6) as u64)
                    .expect("a page's packet is one the room reads");
            }
        }
    }
    // A page that passed a datagram over was not judged on it.
    for (seat, page) in pages.iter().enumerate() {
        let h = page.health();
        assert_eq!((h.late, h.no_baseline, h.refused), (0, 0, 0), "seed {seed}: seat {seat}'s page");
    }
}

/// For a test that a bot looks only at what a player in its seat could see: `a` and `b` are the
/// same to `seat` (what it is shown, and its own state), so its bot must hold and do the same
/// in both. Make `b` from `a` by changing what the seat can't see.
pub fn blind<G: Game>(a: &G, b: &G, seat: usize) {
    assert_eq!(
        crate::seen(a, seat),
        crate::seen(b, seat),
        "seat {seat} is shown something else: change only what it can't see"
    );
    assert_eq!(a.me(seat), b.me(seat), "seat {seat}'s own state is not the same");
    assert_eq!(a.bot(seat), b.bot(seat), "seat {seat}'s bot holds something else for what it can't see");
    assert_eq!(
        a.bot_act(seat),
        b.bot_act(seat),
        "seat {seat}'s bot does something else for what it can't see"
    );
}
