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
