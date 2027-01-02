//! A seat whose line carries smaller datagrams than the kit's largest ([`Room::limit`]) is sent
//! the same match in datagrams of that size: more of them, none larger, and a page reads them as
//! any. Nobody else's are changed by it, and no datagram of anyone's when no seat has a limit.

mod rig;

use netkit_client::Client;
use netkit_room::toy::{Thing, Toy, wander};
use netkit_room::{Replica, Room, seen};
use netkit_sim::wire::MAX_DATAGRAM;
use netkit_sim::{Events, Game, Record, View, record};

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

/// The limit is the line's, not the seat's: whoever has the seat next, or has it still on
/// another line, is sent the kit's own datagrams until their line says otherwise. (Kept, the
/// next player would have the last one's small datagrams for the whole match, and a narrow
/// line's own are asked again by whoever seats them.)
#[test]
fn a_seats_limit_goes_with_the_line_that_had_it() {
    /// `ticks` of the match, and the largest datagram seat 0 was sent in them.
    fn run(room: &mut Room<Toy>, pages: &mut [Client<Toy>], from: u32, ticks: u32) -> usize {
        let (mut largest, mut buf) = (0, [0; MAX_DATAGRAM]);
        for tick in from..from + ticks {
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
                largest = largest.max(if seat == 0 { b.len() } else { 0 });
                pages[seat].receive(b, now).expect("a page reads every datagram the room sent it");
            });
        }
        largest
    }
    let (whole, ..) = played(None, 300);
    for back in [false, true] {
        let mut room = Room::<Toy>::new(7, false);
        let mut pages: Vec<Client<Toy>> = (0..Toy::SEATS).map(|_| Client::new()).collect();
        (0..Toy::SEATS).for_each(|k| assert_eq!(room.join(), Some(k)));
        assert!(room.limit(0, 60));
        let narrow = run(&mut room, &mut pages, 0, 100);
        assert!(narrow <= 60, "{narrow}");
        if back {
            // Their line went, and they are back on another.
            room.hold(0);
            assert!(room.back(0));
            pages[0].resume();
        } else {
            // They left, and someone else has the seat.
            room.leave(0);
            assert_eq!(room.join(), Some(0));
            pages[0] = Client::new();
        }
        let after = run(&mut room, &mut pages, 100, 200);
        println!(
            "back on a new line: {back}; largest {narrow} on the line of 60, {after} after ({whole} with no limit)"
        );
        assert!(after > 60, "{after}: still the size of the line that went");
    }
}

record! { struct Wide { i0: bits(32), i1: bits(32), i2: bits(32), i3: bits(32), i4: bits(32), i5: bits(32), i6: bits(32), i7: bits(32), i8: bits(32), i9: bits(32), i10: bits(32), i11: bits(32), i12: bits(32), i13: bits(32), i14: bits(32), i15: bits(32), i16: bits(32), i17: bits(32), i18: bits(32), i19: bits(32), i20: bits(32), i21: bits(32), i22: bits(32), i23: bits(32), i24: bits(32), i25: bits(32), i26: bits(32), i27: bits(32), i28: bits(32), i29: bits(32), i30: bits(32), i31: bits(32) } }
record! { struct Deed { a0: bits(32), a1: bits(32), a2: bits(32), a3: bits(32), a4: bits(32), a5: bits(32), a6: bits(32), a7: bits(32), a8: bits(32), a9: bits(32), a10: bits(32), a11: bits(32), a12: bits(32), a13: bits(32), a14: bits(32), a15: bits(32), a16: bits(32), a17: bits(32), a18: bits(32), a19: bits(32), a20: bits(32), a21: bits(32), a22: bits(32), a23: bits(32), a24: bits(32), a25: bits(32), a26: bits(32), a27: bits(32), a28: bits(32), a29: bits(32), a30: bits(32), a31: bits(32) } }

/// A game whose players hold and do the most a record can say: 153 bytes a tick's input when
/// all of it changes, and as much an act. It adds up what it was handed.
#[derive(Default)]
struct Heavy {
    held: u64,
    done: u64,
}

impl Game for Heavy {
    const NAME: &'static str = "heavy";
    const SEATS: usize = 1;
    type Input = Wide;
    type Act = Deed;
    type Me = ();
    type Entity = ();
    type Event = ();

    fn new(_: u64) -> Self {
        Self::default()
    }
    fn act(&mut self, _: usize, act: &Deed, _: &mut Events<()>) {
        self.done += u64::from(act.a0);
    }
    fn step(&mut self, inputs: &[Wide], _: &mut Events<()>) {
        self.held += u64::from(inputs[0].i0 != 0);
    }
    fn view(&self, _: usize, _: &mut View<'_, ()>) {}
    fn me(&self, _: usize) {}
    fn hash(&self) -> u64 {
        self.held ^ self.done
    }
}

/// The way up has the same limit: a page's packet says its last eight ticks of input again and
/// the acts not yet done, which for records this large is two kilobytes, more than the server
/// takes or a browser sends, and neither says so to the page. It is written in a datagram's
/// size with fewer of them, and nothing of the match is lost by it.
#[test]
fn a_pages_packet_is_never_larger_than_a_datagram_however_large_the_games_inputs() {
    let mut room = Room::<Heavy>::new(1, false);
    let mut page = Client::<Heavy>::new();
    assert_eq!(room.join(), Some(0));
    let mut buf = [0; 4_096];
    let (mut largest, mut acts) = (0, 0u64);
    for tick in 0..300u32 {
        let now = 1.0 + f64::from(tick) / f64::from(Heavy::TICK_HZ);
        // Every field of what they hold changes every tick, and they act as fast as may be.
        let held = Wide::from_words(&[if tick % 2 == 0 { 0xAAAA_AAAA } else { 0x5555_5555 }; 32]);
        if tick.is_multiple_of(3) && tick < 240 && page.act(Deed::from_words(&[u32::MAX; 32])) {
            acts += 1;
        }
        if page.update(now, held)
            && let Some(n) = page.packet(now, &mut buf)
        {
            largest = largest.max(n);
            room.receive(0, &buf[..n], (now * 1e6) as u64).unwrap();
        }
        room.step();
        room.send((now * 1e6) as u64, &mut |_, b| page.receive(b, now).unwrap());
    }
    println!("the largest packet of 300: {largest} bytes; {acts} acts made");
    assert!(largest > MAX_DATAGRAM * 3 / 4 && largest <= MAX_DATAGRAM, "{largest}");
    let game = room.game();
    assert_eq!(game.done, acts * u64::from(u32::MAX), "every act was done, once");
    assert!(game.held >= 290, "{} ticks of 300 had their input", game.held);
    assert_eq!(room.stats().malformed, 0);
}

/// So has the packet of a page that makes no frames (a tab out of view), which says what it
/// has and the acts it still holds, eight of them at most: more than a datagram of these.
#[test]
fn a_hidden_pages_packet_is_never_larger_than_a_datagram_either() {
    let mut room = Room::<Heavy>::new(1, false);
    let mut page = Client::<Heavy>::new();
    assert_eq!(room.join(), Some(0));
    let mut buf = [0; 4_096];
    let (mut largest, mut acks, mut acts) = (0, 0, 0u64);
    for tick in 0..240u32 {
        let now = 1.0 + f64::from(tick) / f64::from(Heavy::TICK_HZ);
        // A second of frames; then eight acts at once, and no frame after.
        let sent = if tick < 60 {
            page.update(now, Wide::default()).then(|| page.packet(now, &mut buf)).flatten()
        } else {
            while tick == 60 && acts < 8 && page.act(Deed::from_words(&[u32::MAX; 32])) {
                acts += 1;
            }
            let n = page.ack(now, &mut buf);
            (largest, acks) = (largest.max(n.unwrap_or(0)), acks + u32::from(n.is_some()));
            n
        };
        if let Some(n) = sent {
            assert!(n <= MAX_DATAGRAM, "{n} bytes at tick {tick}: the server takes none that large");
            room.receive(0, &buf[..n], (now * 1e6) as u64).unwrap();
        }
        room.step();
        room.send((now * 1e6) as u64, &mut |_, b| page.receive(b, now).unwrap());
    }
    println!("the largest of {acks} packets with no frame: {largest} bytes; {acts} acts made");
    assert!(acts == 8 && largest > MAX_DATAGRAM * 3 / 4, "{acts} acts, {largest} bytes");
    assert_eq!(room.game().done, acts * u64::from(u32::MAX), "every act was done, once");
    assert_eq!((page.acts_waiting(), room.stats().malformed), (0, 0));
}

record! { struct Stick { held: bits(16) } }
record! { struct Long { a0: bits(32), a1: bits(32), a2: bits(32), a3: bits(32), a4: bits(32), a5: bits(32), a6: bits(32), a7: bits(32), a8: bits(32), a9: bits(32), a10: bits(32), a11: bits(32), a12: bits(32), a13: bits(32), a14: bits(32), a15: bits(32), a16: bits(32), a17: bits(32), a18: bits(32), a19: bits(32), a20: bits(32), a21: bits(32), a22: bits(32), a23: bits(32), a24: bits(32), a25: bits(32), a26: bits(32), a27: bits(32), a28: bits(32), a29: bits(32) } }

/// A game of a small input and a large act: two bytes held, and 143 to do something.
#[derive(Default)]
struct Busy(u64);

impl Game for Busy {
    const NAME: &'static str = "busy";
    const SEATS: usize = 1;
    type Input = Stick;
    type Act = Long;
    type Me = ();
    type Entity = ();
    type Event = ();

    fn new(_: u64) -> Self {
        Self::default()
    }
    fn act(&mut self, _: usize, _: &Long, _: &mut Events<()>) {
        self.0 += 1;
    }
    fn step(&mut self, _: &[Stick], _: &mut Events<()>) {}
    fn view(&self, _: usize, _: &mut View<'_, ()>) {}
    fn me(&self, _: usize) {}
    fn hash(&self) -> u64 {
        self.0
    }
}

/// A match of one player over a quarter of a second each way with a tenth of the way up lost,
/// who holds `held` and does `act` every third tick, if any: the ticks the server had no input
/// of theirs for, the acts they made, the game, and their largest packet.
fn lossy<G: Game>(held: fn(u32) -> G::Input, act: Option<G::Act>) -> (usize, u64, Room<G>, usize) {
    use rig::{Rig, Shape};
    let mut rig = Rig::new(Room::<G>::new(3, false), 3);
    rig.held = Box::new(move |_, tick| held(tick));
    let k = rig.join(Shape::clean(250.0));
    rig.pages[k].up.shape.loss = 0.1;
    let mut made = 0;
    for tick in 0..1_200u32 {
        if let Some(act) = act
            && tick.is_multiple_of(3)
            && rig.pages[k].client.act(act)
        {
            made += 1;
        }
        rig.tick();
    }
    let page = &rig.pages[k];
    (page.stood_in(), made, rig.room, page.up.biggest)
}

/// What is lost with a packet is the input only it said, so a packet with acts to leave out
/// still says its newest ticks again: acts wait for the next and are done all the same. A small
/// input beside large acts had every tick but the newest cut from a packet before one act was,
/// and not put back when one was.
#[test]
fn a_packet_too_full_of_acts_still_says_its_input_again() {
    println!("over 250 ms each way, 10% of the way up lost, 1,200 ticks:");
    println!("input, acts                 ticks with no input  acts made  done  largest packet");
    let stick = |tick| Stick { held: tick & 0xFFFF };
    let (quiet, ..) = lossy::<Busy>(stick, None);
    let (stood_in, made, room, largest) = lossy::<Busy>(stick, Some(Long::from_words(&[u32::MAX; 30])));
    let done = room.game().0;
    println!("2 bytes, none {quiet:>32}");
    println!("2 bytes, 143 every third tick {stood_in:>16} {made:>10} {done:>5} {largest:>15}");
    assert!(largest > MAX_DATAGRAM * 3 / 4 && largest <= MAX_DATAGRAM, "{largest}");
    assert!(stood_in <= quiet + 2, "{stood_in} ticks had no input, {quiet} when they do nothing");
    assert!(made > 390 && done + 8 >= made, "{done} of {made}");

    // The largest of both: fewer acts a packet, so that two ticks of input are in each.
    let wide =
        |tick: u32| Wide::from_words(&[if tick.is_multiple_of(2) { 0xAAAA_AAAA } else { 0x5555_5555 }; 32]);
    let (quiet, ..) = lossy::<Heavy>(wide, None);
    let (stood_in, made, room, largest) = lossy::<Heavy>(wide, Some(Deed::from_words(&[u32::MAX; 32])));
    let done = room.game().done / u64::from(u32::MAX);
    println!("153 bytes, none {quiet:>30}");
    println!("153 bytes, 153 every third tick {stood_in:>14} {made:>10} {done:>5} {largest:>15}");
    assert!(largest <= MAX_DATAGRAM, "{largest}");
    assert!(stood_in < 30, "{stood_in} ticks had no input");
    assert!(made > 390 && done * 10 >= made * 9, "{done} of {made}");
}
