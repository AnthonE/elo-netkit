//! A page that isn't ours may send anything. Whatever the bits, what reaches the game is inside
//! the bounds its records declare.

use netkit_room::Room;
use netkit_room::toy::{HALF, Pick, Push, Toy};
use netkit_sim::wire::input::InputPacket;
use netkit_sim::wire::{BitWriter, MAX_FIELDS, Record, fields};
use netkit_sim::{Game, Pcg32};

/// A packet as a page of ours lays it out, its fields any bits at all: `words` says which.
fn raw(tick: u32, first_act: u16, n_acts: u32, words: &mut dyn FnMut(u8) -> u32, buf: &mut [u8]) -> usize {
    fn record<R: Record>(
        w: &mut BitWriter<'_>,
        words: &mut dyn FnMut(u8) -> u32,
        base: &mut [u32; MAX_FIELDS],
    ) {
        let mut cur = [0; MAX_FIELDS];
        for (c, bits) in cur.iter_mut().zip(R::WIDTHS) {
            *c = words(*bits);
        }
        fields::write(w, &cur[..R::LEN], &base[..R::LEN], R::WIDTHS);
        *base = cur;
    }
    let mut w = BitWriter::new(buf);
    w.write_bits(1, 2); // an input packet
    w.write_u8(0);
    w.write_u16(0);
    w.write_u32(0);
    w.write_u16(0);
    w.write_u32(tick);
    w.write_bits(7, 3);
    let mut base = [0; MAX_FIELDS];
    (0..8).for_each(|_| record::<Push>(&mut w, words, &mut base));
    w.write_bits(n_acts, 4);
    if n_acts > 0 {
        w.write_u16(first_act);
        for _ in 0..n_acts {
            w.write_bits(0, 7);
            record::<Pick>(&mut w, words, &mut [0; MAX_FIELDS]);
        }
    }
    assert!(!w.overflowed());
    w.bytes_written()
}

#[test]
fn whatever_bits_a_page_sends_the_game_is_handed_numbers_in_their_bounds() {
    // Each field's every bit set, none, its top bit alone, and dice.
    let mut dice = Pcg32::new(5, 5);
    let mut kinds: [Box<dyn FnMut(u8) -> u32>; 4] = [
        Box::new(|bits| u32::MAX >> (32 - u32::from(bits))),
        Box::new(|_| 0),
        Box::new(|bits| 1 << (bits - 1)),
        Box::new(move |bits| dice.next_u32() >> (32 - u32::from(bits))),
    ];
    let mut buf = [0u8; 256];
    for (k, words) in kinds.iter_mut().enumerate() {
        let len = raw(9, 0, 8, words, &mut buf);
        let p = InputPacket::<Push, Pick>::decode(&buf[..len]).expect("well made");
        for i in &p.inputs[..p.n_inputs] {
            assert!((-1.0..=1.0).contains(&i.x) && (-1.0..=1.0).contains(&i.y), "kind {k}: {i:?}");
        }
        let mut room = Room::<Toy>::new(2, false);
        let seat = room.join().unwrap();
        for t in 1..=300 {
            let len = raw(t + 7, (room.game().picks) as u16, 8, words, &mut buf);
            room.receive(seat, &buf[..len], 0).unwrap();
            room.step();
            let me = room.game().me(seat);
            assert!(me.x.abs() <= HALF && me.y.abs() <= HALF, "kind {k}, tick {t}: {me:?}");
        }
        assert_eq!(room.stats().malformed, 0);
    }
}

#[test]
fn what_an_honest_page_holds_arrives_as_it_was_held() {
    let mut r = Pcg32::new(1, 1);
    for _ in 0..2_000 {
        let held = Push { x: r.between(-1.0, 1.0), y: r.between(-1.0, 1.0) }.crossed();
        let mut p = InputPacket::<Push, Pick> { tick: 3, n_inputs: 1, n_acts: 1, ..Default::default() };
        (p.inputs[0], p.acts[0].act) = (held, Pick { what: r.next_u32() >> 16 });
        let mut buf = [0u8; 64];
        let len = p.encode(&mut buf).unwrap();
        assert_eq!(InputPacket::decode(&buf[..len]).unwrap(), p);
    }
}

/// What the tests above stand on. The toy sends no `float`, so they can't show what one would
/// do: a game that sent one has no room at all (`Room::new`'s examples, which don't compile),
/// and this is the reason it would be given, read here where it can be.
#[test]
fn a_float_is_what_a_room_refuses_and_the_toy_sends_none() {
    netkit_sim::record! { struct Shove { x: range(-1.0, 1.0, 12), speed: float } }
    netkit_sim::record! { struct Hurl { power: float } }
    assert_eq!(InputPacket::<Push, Pick>::REFUSED, None);
    assert!(InputPacket::<Shove, Pick>::REFUSED.unwrap().starts_with("`Shove.speed` is a float"));
    assert!(InputPacket::<Push, Hurl>::REFUSED.unwrap().starts_with("`Hurl.power` is a float"));
    // Through a float field a page's bits arrive as they are: what the refusal keeps out.
    assert!(Shove::from_words(&[0, 0x7FC0_0000]).speed.is_nan());
    assert!(Hurl::from_words(&[0x7F80_0000]).power.is_infinite());
}
