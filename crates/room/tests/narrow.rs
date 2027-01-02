//! A seat whose line carries smaller datagrams than the kit's largest ([`Room::limit`]) is sent
//! the same match in datagrams of that size: more of them, none larger, and a page reads them as
//! any. Nobody else's are changed by it, and no datagram of anyone's when no seat has a limit.

use netkit_client::Client;
use netkit_room::toy::{Thing, Toy, wander};
use netkit_room::{Replica, Room, seen};
use netkit_sim::wire::MAX_DATAGRAM;
use netkit_sim::{Game, Record};

/// A match of the toy with every seat taken, seat 0's line carrying `most` bytes a datagram:
/// the largest each of seats 0 and 1 was sent, how many datagrams seat 0 was, and whether seat
/// 0's page ends with all that seat sees.
fn played(most: Option<usize>, ticks: u32) -> (usize, usize, u64, bool) {
    let mut room = Room::<Toy>::new(7, false);
    let mut pages: Vec<Client<Toy>> = (0..Toy::SEATS).map(|_| Client::new()).collect();
    (0..Toy::SEATS).for_each(|k| assert_eq!(room.join(), Some(k)));
    if let Some(most) = most {
        assert_eq!(room.limit(0, most), most >= Replica::<Toy>::LEAST);
    }
    let (mut largest, mut count) = ([0usize; 2], 0);
    let mut buf = [0; MAX_DATAGRAM];
    for tick in 0..ticks {
        let now = 1.0 + f64::from(tick) / f64::from(Toy::TICK_HZ);
        for (seat, page) in pages.iter_mut().enumerate() {
            if page.update(now, wander(tick, seat))
                && let Some(n) = page.packet(now, &mut buf)
            {
                room.receive(seat, &buf[..n], (now * 1e6) as u64).unwrap();
            }
        }
        room.step();
        room.send((now * 1e6) as u64, &mut |seat, b| {
            if seat < 2 {
                largest[seat] = largest[seat].max(b.len());
            }
            count += u64::from(seat == 0);
            pages[seat].receive(b, now).expect("a page reads every datagram the room sent it");
        });
    }
    let mut has: Vec<(usize, Thing)> = pages[0].newest_things().map(|(id, _, e)| (id, e)).collect();
    has.sort_by_key(|t| t.0);
    let sees: Vec<(usize, Thing)> =
        seen(room.game(), 0).into_iter().map(|(id, e)| (id, e.crossed())).collect();
    (largest[0], largest[1], count, has == sees)
}

#[test]
fn a_seat_on_a_line_of_smaller_datagrams_is_sent_the_match_in_datagrams_that_size() {
    let (own, other, count, all) = played(None, 300);
    println!("seat 0 takes   its largest  another's  datagrams to it  has all it sees");
    println!("{:<12} {own:>13} {other:>10} {count:>16} {all:>15}", "the most");
    assert!(all && own <= MAX_DATAGRAM);
    let whole = (own, other, count);
    assert!(own > 80, "the toy's largest datagram was {own}");
    for most in [80, 60, Replica::<Toy>::LEAST] {
        let (own, other, count, all) = played(Some(most), 300);
        println!("{most:<12} {own:>13} {other:>10} {count:>16} {all:>15}");
        assert!(all, "{most}");
        assert!(own <= most && own < whole.0 && count > whole.2, "{most}: {own} bytes, {count} datagrams");
        assert_eq!(other, whole.1, "nobody else's datagrams are another size for it");
    }
    // A line that carries less than the game can be sent in: said, and sent that size.
    assert_eq!(Replica::<Toy>::LEAST, 44);
    let (own, ..) = played(Some(20), 300);
    assert!(own <= Replica::<Toy>::LEAST, "{own}");
    // And more than the kit's largest is the kit's largest: the same datagrams as with no word.
    assert_eq!(played(Some(9_000), 300), played(None, 300));
}
