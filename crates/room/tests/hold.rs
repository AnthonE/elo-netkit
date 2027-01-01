//! A seat kept for a player whose line has gone: they stay in the game as they were, stepped and
//! sent nothing, and on a new line are told everything again and how much they missed. Beside it,
//! what leaving does instead, which is what a lost line used to do.

use netkit_alloc::{CountingAlloc, count};
use netkit_client::{Client, Heard};
use netkit_room::Room;
use netkit_room::toy::{Pick, Push, Toy};
use netkit_sim::{Record, Who};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

/// A room and a page for each seat that has one, on one clock.
struct Table {
    room: Room<Toy>,
    pages: Vec<(usize, Client<Toy>)>,
    now: f64,
    /// Datagrams made for each seat.
    sent: [u32; 16],
}

impl Table {
    fn new(people: usize) -> Self {
        let mut room = Room::<Toy>::new(11, false);
        let pages = (0..people).map(|_| (room.join().unwrap(), Client::new())).collect();
        Self { room, pages, now: 1.0, sent: [0; 16] }
    }

    /// One tick: a step, what it sends taken by each page, and each page's packet by the room.
    fn tick(&mut self, held: impl Fn(usize) -> Push) {
        self.room.step();
        let (pages, sent) = (&mut self.pages, &mut self.sent);
        let now = self.now + 1.0 / 30.0;
        self.room.send((self.now * 1e6) as u64, &mut |seat, b| {
            sent[seat] += 1;
            if let Some((_, page)) = pages.iter_mut().find(|(s, _)| *s == seat) {
                page.receive(b, now).unwrap();
            }
        });
        self.now = now;
        for (seat, page) in &mut self.pages {
            let mut buf = [0; 1200];
            if page.update(now, held(*seat).crossed())
                && let Some(n) = page.packet(now, &mut buf)
            {
                self.room.receive(*seat, &buf[..n], (now * 1e6) as u64).unwrap();
            }
        }
    }

    fn page(&mut self, seat: usize) -> &mut Client<Toy> {
        &mut self.pages.iter_mut().find(|(s, _)| *s == seat).unwrap().1
    }
}

const RIGHT: Push = Push { x: 1.0, y: 0.0 };
const STILL: Push = Push { x: 0.0, y: 0.0 };

#[test]
fn a_seat_on_hold_is_stepped_and_kept_as_it_was_and_taken_back_hears_it_all_again() {
    let mut t = Table::new(2);
    let (a, b) = (t.pages[0].0, t.pages[1].0);
    (0..30).for_each(|_| t.tick(|_| RIGHT));
    assert!(t.page(a).act(Pick { what: 5 }));
    (0..30).for_each(|_| t.tick(|_| RIGHT));
    let before = t.room.game().at[a];
    assert_eq!(before.picked, 5);

    // Their line goes. The page is gone with it; the seat, and who they are in the game, stay.
    t.room.hold(a);
    t.pages.retain(|(s, _)| *s != a);
    let sent = t.sent[a];
    assert!(t.page(b).act(Pick { what: 9 }));
    for _ in 0..90 {
        let ((), heap) = count(|| t.tick(|_| STILL));
        assert_eq!(heap, 0, "a tick with a seat on hold allocated");
    }
    assert!(t.room.away(a) && t.room.who(a) == Some(Who::Person) && t.room.people() == 2);
    assert!(t.room.game().here[a], "the game was told they left");
    assert_eq!(t.room.game().at[a].picked, 5, "what they had is gone");
    assert_eq!(t.sent[a], sent, "datagrams were made for a seat with no line");
    assert!(t.sent[b] > 80, "and the other player was kept waiting");
    // They were stepped all the while, by the game's own rule for an input that never came:
    // their last for a few ticks, then hands off. So they went on a little, and stopped.
    let held = t.room.game().at[a];
    assert!(held.x > before.x && held.x < before.x + 2.0, "{} then {}", before.x, held.x);

    // Back, on a new line and a page that knows nothing: the same seat, and all of it told again.
    let ((), heap) = count(|| assert!(t.room.back(a)));
    assert_eq!(heap, 0);
    assert!(!t.room.away(a));
    t.pages.push((a, Client::new()));
    let mut heard = vec![];
    for _ in 0..60 {
        t.tick(|_| STILL);
        let now = t.now;
        while let Some(h) = t.page(a).heard(now) {
            heard.push(h);
        }
    }
    let now = t.now;
    let me = t.page(a).me(now).expect("nothing reached the page that came back");
    assert_eq!((me.picked, me.x, me.y), (5, held.x, held.y), "they are not who they were");
    // What they did not hear while away is said as a count, once: never passed over in silence.
    assert!(matches!(heard[..], [Heard::Missed(1)]), "{heard:?}");
    // And they play on: what they hold moves them again, and what they do is done.
    assert!(t.page(a).act(Pick { what: 6 }));
    (0..30).for_each(|_| t.tick(|s| if s == a { Push { x: -1.0, y: 0.0 } } else { STILL }));
    let after = t.room.game().at[a];
    assert!(after.x < held.x - 3.0 && after.picked == 6, "{held:?} then {after:?}");
}

#[test]
fn a_leave_gives_up_what_a_hold_keeps() {
    let mut t = Table::new(1);
    let a = t.pages[0].0;
    (0..10).for_each(|_| t.tick(|_| STILL));
    assert!(t.page(a).act(Pick { what: 5 }));
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert_eq!(t.room.game().at[a].picked, 5);
    // A hold that runs out is a leave, as a lost line always was: the game is told, and whoever
    // sits there next is someone new.
    t.room.hold(a);
    t.room.leave(a);
    assert!(!t.room.away(a) && t.room.people() == 0 && !t.room.game().here[a]);
    assert!(!t.room.back(a), "a seat nobody holds was taken back");
    assert_eq!(t.room.join(), Some(a));
    assert_eq!(t.room.game().at[a].picked, 0);
    assert!(!t.room.away(a));
}

#[test]
fn only_a_person_is_held_and_a_seat_not_on_hold_can_still_be_taken_to_a_new_line() {
    let mut room = Room::<Toy>::new(3, true);
    // A bot's seat is nobody's to keep or to take back.
    room.hold(5);
    assert!(!room.away(5) && !room.back(5));
    // A player whose old line the room has not yet found gone: the new one takes over all the
    // same, and they are who they were.
    let a = room.join().unwrap();
    (0..10).for_each(|_| room.step());
    let at = room.game().at[a];
    assert!(room.back(a));
    assert_eq!((room.who(a), room.game().at[a]), (Some(Who::Person), at));
}

/// Takes `seat`'s page off the table: nothing made for it arrives, and it sends nothing. (A line
/// that is dead, and not yet found to be.)
fn unplug(t: &mut Table, seat: usize) -> Client<Toy> {
    let k = t.pages.iter().position(|(s, _)| *s == seat).unwrap();
    t.pages.remove(k).1
}

/// Everything `seat`'s page hears over `ticks`.
fn hears(t: &mut Table, seat: usize, ticks: u32) -> Vec<Heard<netkit_room::toy::Picked>> {
    let mut heard = vec![];
    for _ in 0..ticks {
        t.tick(|_| STILL);
        let now = t.now;
        while let Some(h) = t.page(seat).heard(now) {
            heard.push(h);
        }
    }
    heard
}

/// What was told to a line that was dead and not yet found so is not passed over in silence when
/// the seat goes to a new line: it is in the count the player is told, whether the seat was put
/// on hold in between or taken straight over.
#[test]
fn what_was_waiting_on_the_old_line_is_counted_when_the_seat_goes_to_a_new_one() {
    for held_first in [true, false] {
        let mut t = Table::new(2);
        let (a, b) = (t.pages[0].0, t.pages[1].0);
        (0..50).for_each(|_| t.tick(|_| STILL));
        // The line dies: the room goes on making datagrams for it, as QUIC lets it for seconds.
        unplug(&mut t, a);
        (0..10).for_each(|_| t.tick(|_| STILL));
        assert!(t.page(b).act(Pick { what: 9 }));
        (0..60).for_each(|_| t.tick(|_| STILL));
        if held_first {
            // Found gone at last, and something more is told while the seat is kept.
            t.room.hold(a);
            assert!(t.page(b).act(Pick { what: 10 }));
            (0..30).for_each(|_| t.tick(|_| STILL));
        }
        let dropped = t.room.stats().events_dropped;
        assert!(t.room.back(a));
        t.pages.push((a, Client::new()));
        let heard = hears(&mut t, a, 60);
        let told = if held_first { 2 } else { 1 };
        assert!(matches!(heard[..], [Heard::Missed(n)] if n == told), "held {held_first}: {heard:?}");
        let stats = t.room.stats();
        assert_eq!(
            stats.events_dropped - dropped,
            u64::from(told),
            "what waited on the dead line is in no count"
        );
        assert!(stats.event_gaps >= 1);
    }
}

/// The twin: a player whose line never went is told of nothing missed by any of this, and one
/// taken back with nothing waiting hears no count at all.
#[test]
fn a_seat_taken_back_with_nothing_unheard_is_told_of_no_gap() {
    let mut t = Table::new(2);
    let (a, b) = (t.pages[0].0, t.pages[1].0);
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert!(t.page(b).act(Pick { what: 9 }));
    (0..60).for_each(|_| t.tick(|_| STILL));
    t.room.hold(a);
    unplug(&mut t, a);
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert!(t.room.back(a));
    t.pages.push((a, Client::new()));
    assert!(hears(&mut t, a, 60).is_empty());
    assert_eq!((t.room.stats().events_dropped, t.room.stats().event_gaps), (0, 0));
    assert_eq!(t.page(b).health().events_missed, 0);
}

/// An act the page still holds when its line goes is done once, whichever line it arrives on:
/// one the server never had is done when the seat is taken back, one it had done and could not
/// say so of is not done again, and one made while away goes with them.
#[test]
fn an_act_held_when_the_line_went_is_done_once_on_the_new_line() {
    let mut t = Table::new(2);
    let a = t.pages[0].0;
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert!(t.page(a).act(Pick { what: 3 }));
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert_eq!((t.room.game().picks, t.page(a).acts_waiting()), (1, 0));

    // One that reaches the server on the line's last packet, and whose doing is never heard of.
    assert!(t.page(a).act(Pick { what: 4 }));
    let (now, mut buf) = (t.now + 1.0 / 30.0, [0; 1200]);
    assert!(t.page(a).update(now, STILL));
    let n = t.page(a).packet(now, &mut buf).unwrap();
    t.room.receive(a, &buf[..n], (now * 1e6) as u64).unwrap();
    let mut page = unplug(&mut t, a);
    // And one made as the line went, which never left the page.
    assert!(page.act(Pick { what: 5 }));
    (0..10).for_each(|_| t.tick(|_| STILL));
    assert_eq!(
        (t.room.game().picks, page.acts_waiting()),
        (2, 2),
        "the server did one; the page knows of neither"
    );
    t.room.hold(a);
    (0..30).for_each(|_| t.tick(|_| STILL));
    // While away they do one more: it waits with the other.
    assert!(page.act(Pick { what: 6 }));

    assert!(t.room.back(a));
    page.resume();
    t.pages.push((a, page));
    (0..40).for_each(|_| t.tick(|_| STILL));
    // 4 was not done again; 5 and 6 were done, once each and in order.
    assert_eq!((t.room.game().picks, t.room.game().at[a].picked), (4, 6));
    assert_eq!(t.page(a).acts_waiting(), 0);
    // And what they do next is numbered on from there.
    assert!(t.page(a).act(Pick { what: 7 }));
    (0..20).for_each(|_| t.tick(|_| STILL));
    assert_eq!((t.room.game().picks, t.room.game().at[a].picked), (5, 7));
}

/// A page that knows nothing (a program that dials again with its token and a new client) is
/// told where the seat's acts are numbered from: what it does is done, not taken for old news.
#[test]
fn a_new_client_in_a_seat_taken_back_has_its_acts_done() {
    let mut t = Table::new(1);
    let a = t.pages[0].0;
    (0..30).for_each(|_| t.tick(|_| STILL));
    for what in 1..=3 {
        assert!(t.page(a).act(Pick { what }));
        (0..20).for_each(|_| t.tick(|_| STILL));
    }
    // Held by the old client and never sent: let go with it, as it is not the one that returns.
    let mut old = unplug(&mut t, a);
    assert!(old.act(Pick { what: 99 }));
    t.room.hold(a);
    (0..10).for_each(|_| t.tick(|_| STILL));
    assert!(t.room.back(a));
    t.pages.push((a, Client::new()));
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert!(t.page(a).act(Pick { what: 8 }));
    (0..30).for_each(|_| t.tick(|_| STILL));
    assert_eq!((t.room.game().picks, t.room.game().at[a].picked), (4, 8));
}
