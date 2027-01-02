//! A match written down and played again: over lines that lose, with seats kept and taken back,
//! people leaving and coming, acts faster than their pace and bots in every other seat, a new
//! game handed the tape comes to the same [`Game::hash`] at every second and at the end.

mod rig;

use netkit_alloc::{CountingAlloc, count};
use netkit_client::Client;
use netkit_room::tape::{End, Played, Refused, replay};
use netkit_room::toy::{Me, Pick, Picked, Push, Thing, Toy, wander};
use netkit_room::{Room, rules};
use netkit_sim::{Events, Game, Salt, View, Who};
use rig::{Rig, Shape};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

/// The toy with what a tape must get right that the toy has none of: bots that act, and a
/// stand-in that is no input a page could send. `RULE` is one rule of it, which 150 ticks of
/// bots never come to: two builds of one game that [`rules`] takes for the same. Its hash takes
/// in every input and act it was ever handed, and a roll by the salt it was handed, so no bit
/// of any of them can be wrong and not show.
struct Odd<const RULE: u32>(Toy, u32, u64);

fn fold(h: &mut u64, bits: u32) {
    *h = (*h ^ u64::from(bits)).wrapping_mul(0x100_0000_01b3);
}

/// The pick the rule is about.
const MARKED: u32 = 4_242;

impl<const RULE: u32> Game for Odd<RULE> {
    const NAME: &'static str = "odd";
    const SEATS: usize = Toy::SEATS;
    const MAX_ENTITIES: usize = Toy::MAX_ENTITIES;
    const HOLD_SECS: u32 = 20;
    type Input = Push;
    type Act = Pick;
    type Me = Me;
    type Entity = Thing;
    type Event = Picked;

    fn new(seed: u64) -> Self {
        Odd(Toy::new(seed), 0, 0)
    }
    fn salted(&mut self, salt: Salt) {
        let roll = salt.draw(1, 2, 3);
        fold(&mut self.2, roll as u32);
        fold(&mut self.2, (roll >> 32) as u32);
    }
    fn join(&mut self, seat: usize, who: Who) {
        self.0.join(seat, who);
        fold(&mut self.2, 2 + seat as u32 * 2 + u32::from(who == Who::Bot));
    }
    fn leave(&mut self, seat: usize) {
        self.0.leave(seat);
        fold(&mut self.2, 1 + seat as u32 * 2);
    }
    fn act(&mut self, seat: usize, a: &Pick, events: &mut Events<Picked>) {
        self.0.act(seat, a, events);
        fold(&mut self.2, a.what << 8 | seat as u32);
        if a.what == MARKED {
            self.0.at[seat].x += RULE as f32;
        }
    }
    fn step(&mut self, inputs: &[Push], events: &mut Events<Picked>) {
        self.1 += 1;
        inputs.iter().for_each(|i| [i.x, i.y].iter().for_each(|v| fold(&mut self.2, v.to_bits())));
        self.0.step(inputs, events);
    }
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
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
    fn bot_act(&self, seat: usize) -> Option<Pick> {
        (self.1 % 50 == seat as u32).then_some(Pick { what: self.1 })
    }
    /// A third of the last, which is on no step of the range: it reaches the game as it crosses.
    fn stand_in(last: &Push, _: u32) -> Push {
        Push { x: last.x * 0.37, y: last.y * 0.37 }
    }
    fn hash(&self) -> u64 {
        self.0.hash() ^ self.2
    }
}

/// Takes what the room has written, as a server does: now and then, and not always all of it.
fn take<G: Game>(room: &mut Room<G>, tape: &mut Vec<u8>) {
    let n = room.tape().len().saturating_sub(room.tick() as usize % 3);
    tape.extend_from_slice(&room.tape()[..n]);
    room.took(n);
}

/// What a match did that a tape must carry.
struct Match {
    tape: Vec<u8>,
    ticks: u32,
    hash: u64,
    /// Every line's bytes, both ways, as one number.
    said: u64,
    stood_in: usize,
    deferred: u64,
    /// The tick the marked pick was made by.
    marked: u32,
    /// Where the tape says a seat was kept, taken back, and another kept: each mark's place, and
    /// the byte it is (what it is in three bits, then the seat).
    marks: [(usize, u8); 3],
}

/// Forty seconds of six people, and ten bots if there are `bots`, over lines that lose: a line cut and its seat kept
/// and taken back, another given up, one who leaves and one who comes, and acts all the while.
fn played<const RULE: u32>(taped: bool, bots: bool) -> Match {
    // (With a salt of its own, as a server's room has: it is on the tape, and the game rolls by it.)
    let room = Room::<Odd<RULE>>::salted(7, Salt::new(*b"a salt, 16 bytes"), bots, taped);
    let mut rig = Rig::new(room, 99);
    let shape = Shape { shuffle: 0.1, shuffle_ms: 80.0, twice: 0.05, ..Shape::lossy(50.0, 20.0, 0.1) };
    (0..6).for_each(|_| _ = rig.join(shape));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    let (mut tape, mut stood_in, mut marked, mut marks) = (vec![], 0, 0, [(0, 0); 3]);
    for n in 0..1_200 {
        let now = rig.now;
        if n % 20 == 7 {
            rig.pages.iter_mut().for_each(|p| _ = p.client.act(Pick { what: n }));
        }
        match n {
            // Faster than the pace lets a seat act: some wait their turn.
            100..200 => _ = rig.pages[2].client.act(Pick { what: 9_000 + n }),
            // A line goes, its seat is kept, and the player is back on another.
            200 => {
                rig.pages[1].up.cut(now, f64::INFINITY);
                rig.pages[1].down.cut(now, f64::INFINITY);
                marks[0] = (tape.len() + rig.room.tape().len(), 4 | (rig.pages[1].seat as u8) << 3);
                rig.room.hold(rig.pages[1].seat);
            }
            320 => {
                marks[1] = (tape.len() + rig.room.tape().len(), 5 | (rig.pages[1].seat as u8) << 3);
                assert!(rig.room.back(rig.pages[1].seat));
                rig.pages[1].client = Client::new();
                rig.pages[1].up.mend();
                rig.pages[1].down.mend();
            }
            // Another goes and nobody comes back for the seat: a bot has it.
            400 => {
                marks[2] = (tape.len() + rig.room.tape().len(), 4 | (rig.pages[4].seat as u8) << 3);
                rig.room.hold(rig.pages[4].seat);
            }
            520 => {
                stood_in += rig.pages[4].stood_in();
                let gone = rig.pages.remove(4);
                rig.room.leave(gone.seat);
            }
            // Someone leaves, and someone new sits down where a bot was.
            600 => {
                stood_in += rig.pages[0].stood_in();
                let gone = rig.pages.remove(0);
                rig.room.leave(gone.seat);
            }
            700 => _ = rig.join(shape),
            // A way up that is down for two seconds: stood in for, all of them.
            800 => rig.pages[2].up.cut(now, 2.0),
            900 => {
                assert!(rig.pages[3].client.act(Pick { what: MARKED }));
                marked = rig.room.tick() + 1;
            }
            _ => {}
        }
        rig.tick();
        take(&mut rig.room, &mut tape);
    }
    rig.room.end();
    tape.extend_from_slice(rig.room.tape());
    let all = rig.pages.iter().flat_map(|p| [p.down.said, p.up.said]);
    Match {
        tape,
        ticks: rig.room.tick(),
        hash: rig.room.game().hash(),
        said: all.fold(0xcbf2_9ce4_8422_2325, |h, said| (h ^ said).wrapping_mul(0x100_0000_01b3)),
        stood_in: stood_in + rig.pages.iter().map(|p| p.stood_in()).sum::<usize>(),
        deferred: rig.room.stats().acts_deferred,
        marked,
        marks,
    }
}

#[test]
fn a_match_over_bad_lines_plays_again_to_the_same_hash() {
    let m = played::<0>(true, true);
    // It was such a match: inputs stood in for, acts made to wait, picks by people and by bots.
    assert!(m.stood_in > 100 && m.deferred > 0, "{} stood in for, {} deferred", m.stood_in, m.deferred);
    let again = replay::<Odd<0>>(&m.tape);
    assert_eq!(again, Ok(Played { ticks: m.ticks, checked: m.ticks, end: End::Finished }));
    println!(
        "{} ticks, {} seats: a tape of {} bytes, {:.1} a tick",
        m.ticks,
        Toy::SEATS,
        m.tape.len(),
        m.tape.len() as f64 / f64::from(m.ticks)
    );

    // With no bots the seats people left stay empty, and are stepped with nothing held.
    let bare = played::<0>(true, false);
    let again = replay::<Odd<0>>(&bare.tape);
    assert_eq!(again, Ok(Played { ticks: bare.ticks, checked: bare.ticks, end: End::Finished }));
    assert_ne!(bare.hash, m.hash);

    // Written down or not, the same match: every byte on every line, and where the game ends.
    let plain = played::<0>(false, true);
    assert!(plain.tape.is_empty());
    assert_eq!((plain.said, plain.hash, plain.ticks), (m.said, m.hash, m.ticks));
}

#[test]
fn a_seat_kept_and_one_taken_back_are_on_the_tape_where_they_happened() {
    let m = played::<0>(true, true);
    for (at, mark) in m.marks {
        assert_eq!(m.tape[at], mark, "at {at}");
        // The game is told nothing of one, so with another seat in it the match is the same;
        // with the bit after it set, nothing of ours wrote it.
        let mut other = m.tape.clone();
        other[at] ^= 1 << 3;
        assert!(matches!(replay::<Odd<0>>(&other), Ok(Played { end: End::Finished, .. })));
        other[at] ^= 1 << 7;
        assert!(matches!(replay::<Odd<0>>(&other), Err(Refused::Malformed { .. })), "at {at}");
    }
}

#[test]
fn a_build_whose_rule_differs_is_named_at_the_first_second_it_shows() {
    // One rule apart, and not where a few seconds of bots would find it: let in as the same.
    assert_eq!(rules::<Odd<0>>(), rules::<Odd<1>>());
    let m = played::<0>(true, true);
    let hz = Toy::TICK_HZ;
    let (same, tick) = ((m.marked - 1) / hz * hz, m.marked.div_ceil(hz) * hz);
    // (The pick is done at its tick or a few after, over lines like these.)
    match replay::<Odd<1>>(&m.tape) {
        Err(Refused::Differs { tick: t, same: s }) if s >= same && t - s == hz && t <= tick + hz => {}
        other => panic!("{other:?}, with the pick made by tick {}", m.marked),
    }
    assert!(replay::<Odd<0>>(&m.tape).is_ok());
}

#[test]
fn a_tape_cut_anywhere_is_cut_short_and_the_same_up_to_there() {
    let m = played::<0>(true, true);
    let mut last = 0;
    for cut in (0..m.tape.len()).rev().step_by(7).chain(0..56) {
        match replay::<Odd<0>>(&m.tape[..cut]) {
            Ok(Played { ticks, checked, end: End::CutShort }) => {
                assert!(checked <= ticks && ticks <= m.ticks && ticks - checked < Toy::TICK_HZ);
                last = last.max(ticks);
            }
            Err(Refused::NotOne) if cut < 46 => {}
            other => panic!("cut at {cut} of {}: {other:?}", m.tape.len()),
        }
    }
    assert_eq!(last, m.ticks, "cut just before its end, every step is there");
}

#[test]
fn a_tape_of_another_game_or_version_or_none_is_refused_by_name() {
    let m = played::<0>(true, true);
    assert_eq!(replay::<Toy>(&m.tape), Err(Refused::OtherBuild { game: "odd".into() }));
    let mut other = m.tape.clone();
    other[4] = 9;
    assert_eq!(replay::<Odd<0>>(&other), Err(Refused::Version(9)));
    assert_eq!(replay::<Odd<0>>(b"not a tape, but long enough to be"), Err(Refused::NotOne));
    assert_eq!(replay::<Odd<0>>(&[]), Err(Refused::NotOne));
    // Bytes after its end, and a frame nothing writes: not played as if they were not there.
    let mut more = m.tape.clone();
    more.push(0);
    assert_eq!(replay::<Odd<0>>(&more), Err(Refused::Malformed { tick: m.ticks }));
    // Its end with a bit set after it: as much damage as bytes after it.
    let mut padded = m.tape.clone();
    *padded.last_mut().unwrap() ^= 0x80;
    assert_eq!(replay::<Odd<0>>(&padded), Err(Refused::Malformed { tick: m.ticks }));
}

#[test]
fn a_wrong_bit_is_told_or_changes_nothing_the_game_was_handed() {
    // The game's hash takes in every call made of it, so a tape that plays to its end handed
    // it the same ones. A wrong bit must be refused, or leave exactly that: never a match that
    // stops early and is called the same as far as it goes.
    let m = played::<0>(true, true);
    let whole = Ok(Played { ticks: m.ticks, checked: m.ticks, end: End::Finished });
    let marks = m.marks.map(|(at, _)| at);
    // (Every bit of one byte in eight, and of the first and last few: the seed and the salt
    // are among the first.)
    let tried = (0..m.tape.len()).filter(|at| at % 8 == 0 || *at < 56 || at + 40 > m.tape.len());
    let (mut wrong, mut told) = (0, 0);
    for bit in tried.flat_map(|at| (0..8).map(move |b| at * 8 + b)).filter(|b| !marks.contains(&(b / 8))) {
        let mut bad = m.tape.clone();
        bad[bit / 8] ^= 1 << (bit % 8);
        match replay::<Odd<0>>(&bad) {
            Err(_) => told += 1,
            same => assert_eq!(same, whole, "bit {bit} of {}", m.tape.len() * 8),
        }
        wrong += 1;
    }
    println!("{told} of {wrong} single wrong bits were told");
    // The rest are the same inputs written another way: a seat said to hold something else
    // that holds what it did, and a step past a range's last, which is its last.
    assert!(told * 50 > wrong * 49);
}

#[test]
fn a_tape_nobody_takes_away_is_broken_off_and_the_match_goes_on() {
    let mut room = Room::<Odd<0>>::taped(7, true);
    let mut plain = Room::<Odd<0>>::new(7, true);
    let seat = room.join().unwrap();
    assert_eq!(plain.join(), Some(seat));
    let ((), heap) = count(|| (0..3_000).for_each(|_| room.step()));
    (0..3_000).for_each(|_| plain.step());
    assert_eq!(heap, 0);
    assert_eq!((room.stats().tape_broken, room.game().hash()), (1, plain.game().hash()));
    // It says so where it stops, and is the same match up to there.
    room.end();
    let full = room.tape().to_vec();
    match replay::<Odd<0>>(&full) {
        Ok(Played { ticks, end: End::Broken, .. }) if ticks > 60 && ticks < 3_000 => {}
        other => panic!("{other:?}"),
    }
    // Nothing is after where it was broken off: with a byte there, it is damage.
    let more = [&full[..], &[0]].concat();
    assert!(matches!(replay::<Odd<0>>(&more), Err(Refused::Malformed { .. })));
    // Taken away after that, there is nothing more to take.
    room.took(full.len());
    (0..30).for_each(|_| room.step());
    assert!(room.tape().is_empty());
}
