//! What a page is told of time, and what it does when it is told nothing: the round trip it
//! reads in a room that has only just been made, the player's own prediction when no word of
//! them comes for a long while, and input that goes on whatever the server's time does.

mod rig;

use std::collections::VecDeque;

use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{Push, Toy, wander};
use netkit_sim::{Record, Who};
use rig::{Did, Rig, Shape};

/// A page whose clock has run `age` seconds joins a room that is made as it does (the room's own
/// clock starts there), over a line of `ms` each way. Every round trip it reads in its first
/// three seconds, but the one it has before it has timed any (ms).
fn first_round_trips(age: f64, ms: f64) -> Vec<f32> {
    let mut room = Room::<Toy>::new(3, true);
    let seat = room.join().unwrap();
    let mut page = Client::<Toy>::new();
    let (mut down, mut up) = (VecDeque::<(f64, Vec<u8>)>::new(), VecDeque::<(f64, Vec<u8>)>::new());
    let (mut read, unread) = (vec![], page.health().rtt_ms);
    // A frame every 120th of a second; the room steps on every fourth.
    for frame in 0..360 {
        let t = f64::from(frame) / 120.0;
        if frame % 4 == 0 {
            while up.front().is_some_and(|(at, _)| *at <= t) {
                let (at, b) = up.pop_front().unwrap();
                room.receive(seat, &b, (at * 1e6) as u64).unwrap();
            }
            room.step();
            room.send((t * 1e6) as u64, &mut |_, b| down.push_back((t + ms / 1000.0, b.to_vec())));
        }
        while down.front().is_some_and(|(at, _)| *at <= t) {
            let (at, b) = down.pop_front().unwrap();
            page.receive(&b, age + at).unwrap();
        }
        let mut buf = [0; 1200];
        if page.update(age + t, Push { x: 1.0, y: 0.0 }.crossed())
            && let Some(n) = page.packet(age + t, &mut buf)
        {
            up.push_back((t + ms / 1000.0, buf[..n].to_vec()));
        }
        if page.health().rtt_ms != unread {
            read.push(page.health().rtt_ms);
        }
    }
    read
}

/// Until a player's first packet has come there is nothing of theirs to time a round trip by,
/// and the room says so. (It said how old the room was, which read as a hold: a page three
/// seconds old in a new room took that for a round trip of half a second.)
#[test]
fn a_new_room_times_no_round_trip_before_it_has_a_packet_to_time_by() {
    for age in [0.0, 0.4, 3.0, 37.0, 700.0] {
        let read = first_round_trips(age, 80.0);
        let (least, most) = read.iter().fold((f32::MAX, 0.0f32), |(a, b), r| (a.min(*r), b.max(*r)));
        println!("a page {age} s old, 160 ms there and back: read {least:.0} to {most:.0} ms");
        assert!(read.len() > 200, "{age}: it is timed within the second");
        assert!(least > 155.0 && most < 170.0, "{age}: read {least} to {most} ms");
    }
}

/// Where a page's player is drawn, frame by frame, while the way down is cut for `secs` from ten
/// seconds in and the way up carries on: how far they were moved on their own page after the cut
/// began and after it ended, the longest the page said they were stale for, the most it said it
/// had heard nothing for (ms), and whether anyone was stood in for or unseated.
struct Cut {
    walked: f32,
    stood_from: Option<f64>,
    stale: f64,
    silent: f32,
    stood_in: usize,
    seated: bool,
    /// How far from where the server has them they are drawn, a second after word is back.
    off: f32,
}

fn cut_down(secs: f64) -> Cut {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 5);
    let me = rig.join(Shape::clean(50.0));
    // Always the same way: a walk that a wall does not stop inside the test.
    rig.held = Box::new(|_, _| Push { x: 0.3, y: 0.1 }.crossed());
    rig.ticks(300);
    let (went, stood) = (rig.now, rig.pages[me].stood_in());
    rig.pages[me].down.cut(went, secs);
    let mut c =
        Cut { walked: 0.0, stood_from: None, stale: 0.0, silent: 0.0, stood_in: 0, seated: true, off: 0.0 };
    let (mut last, mut stale_since) = (None::<(f32, f32)>, None::<f64>);
    while rig.now < went + secs + 1.0 {
        if rig.step() != Did::Frame(me) {
            continue;
        }
        let (now, p) = (rig.now, &rig.pages[me]);
        let (is, h) = (p.client.me(now).unwrap(), p.client.health());
        c.silent = c.silent.max(h.silent_ms);
        if now < went + secs {
            if let Some((x, y)) = last {
                let step = (is.x - x).hypot(is.y - y);
                c.walked += step;
                if step == 0.0 {
                    c.stood_from.get_or_insert(now - went);
                } else {
                    assert!(c.stood_from.is_none(), "{secs} s: moved on again with no word");
                }
            }
            last = Some((is.x, is.y));
        }
        match (h.stale, stale_since) {
            (true, None) => stale_since = Some(now),
            (false, Some(since)) => (c.stale, stale_since) = (c.stale.max(now - since), None),
            _ => {}
        }
        c.seated &= rig.room.who(p.seat) == Some(Who::Person);
    }
    assert!(stale_since.is_none(), "{secs} s: still stale a second after word came back");
    let (p, at) = (&rig.pages[me], rig.room.game().at[rig.pages[me].seat]);
    let is = p.client.me(rig.now).unwrap();
    // (They are drawn where their input of a moment on has them: a few ticks' walk ahead.)
    c.off = (is.x - at.x).hypot(is.y - at.y);
    c.stood_in = p.stood_in() - stood;
    c
}

/// With no word of them for longer than a line's outage is, a player is not walked on and on by
/// their own page: it stops where the last word and three seconds of their input have them, and
/// says it is stale. Their input goes up as ever, nobody is stood in for or unseated, and when
/// word comes they are where the server has them.
#[test]
fn a_player_is_not_predicted_on_without_end_when_no_word_of_them_comes() {
    for secs in [5.0, 8.0] {
        let c = cut_down(secs);
        println!(
            "the way down cut {secs} s: walked {:.1} on their own page, stopped {:.2} s in, stale {:.2} s, silent {:.0} ms at most, {} ticks stood in, {:.2} from the server's place a second after",
            c.walked,
            c.stood_from.unwrap_or(f64::NAN),
            c.stale,
            c.silent,
            c.stood_in,
            c.off
        );
        // The toy walks 6 a second at full stick: this one 0.32 of that, for three seconds.
        let stopped = c.stood_from.expect("they are stopped");
        assert!((2.8..3.3).contains(&stopped), "{secs} s: stopped {stopped} s in");
        assert!(c.walked < 6.0 * 0.32 * 3.3, "{secs} s: walked {}", c.walked);
        assert!((c.stale - (secs - stopped)).abs() < 0.3, "{secs} s: stale for {} s", c.stale);
        assert!(f64::from(c.silent) > secs * 1000.0 - 100.0, "{secs} s: silent {} ms", c.silent);
        assert!(c.seated && c.stood_in == 0, "{secs} s: {} ticks stood in", c.stood_in);
        assert!(c.off < 1.0, "{secs} s: {} from where the server has them", c.off);
    }
}

/// The twin: an outage a line comes back from is walked through as before. Nothing is said to
/// be stale, and the player is moved on their own page for all of it.
#[test]
fn an_outage_of_two_seconds_is_walked_through_and_nothing_is_stale() {
    for secs in [0.5, 1.0, 2.0, 2.5] {
        let c = cut_down(secs);
        println!(
            "the way down cut {secs} s: walked {:.1}, stale {:.2} s, silent {:.0} ms at most",
            c.walked, c.stale, c.silent
        );
        assert!(c.stood_from.is_none() && c.stale == 0.0, "{secs} s: stopped at {:?}", c.stood_from);
        assert!(c.walked > 6.0 * 0.31 * (secs as f32 - 0.1), "{secs} s: walked {}", c.walked);
        assert!(c.seated && c.stood_in == 0 && c.off < 1.0, "{secs} s: {} off", c.off);
    }
}

/// The longest a page sent nothing for (s) and the most its newest input's tick went back, from
/// when `fault` is done to the rig at ten seconds for ten more.
fn quiet(fault: impl FnOnce(&mut Rig<Toy>, usize)) -> (f64, u32, usize) {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    let me = rig.join(Shape::clean(50.0));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(300);
    let (went, stood) = (rig.now, rig.pages[me].stood_in());
    fault(&mut rig, me);
    let (mut sent, mut last, mut quiet, mut back) = (rig.pages[me].up.offered, rig.now, 0.0f64, 0);
    let mut newest = rig.pages[me].client.ticks().1;
    while rig.now < went + 10.0 {
        if rig.step() == Did::Frame(me) && rig.pages[me].awake() {
            let p = &rig.pages[me];
            if p.up.offered != sent {
                (quiet, sent, last) = (quiet.max(rig.now - last), p.up.offered, rig.now);
            }
            back = back.max(newest.saturating_sub(p.client.ticks().1));
            newest = p.client.ticks().1;
        }
    }
    (quiet, back, rig.pages[me].stood_in() - stood)
}

/// Whatever the server's time is found to have done, and whatever is read in a burst, the
/// player's input is never taken back and the page never falls silent: it makes a tick at least
/// every other one, so the server has its acks and its input all the while. (A clock put back
/// at once made no input until time had caught up with the newest it had: a second of nothing
/// when the server's tick came a second late.)
#[test]
fn input_goes_on_whatever_the_servers_time_does() {
    type Fault = (&'static str, fn(&mut Rig<Toy>, usize));
    let faults: [Fault; 4] = [
        ("the server's tick a second late", |rig, _| rig.late(1.0)),
        ("the server's tick a quarter second late", |rig, _| rig.late(0.25)),
        ("the way down stalled a second", |rig, me| {
            let now = rig.now;
            rig.pages[me].down.stall(now, 1.0);
        }),
        ("the line 280 ms longer at once", |rig, me| rig.pages[me].line(Shape::clean(190.0))),
    ];
    for (name, fault) in faults {
        let (quiet, back, stood) = quiet(fault);
        println!(
            "{name}: sent nothing for {:.0} ms at most, input back {back} ticks, {stood} stood in",
            quiet * 1000.0
        );
        assert!(quiet < 0.11, "{name}: the page sent nothing for {quiet} s");
        assert_eq!(back, 0, "{name}: the newest input's tick went back");
    }
}

/// The twin of a page that stopped for a moment: one that is slow all the time sends in bursts
/// as a matter of course, and is given the lead that takes. Every tick's input is its own.
#[test]
fn a_page_that_is_always_slow_is_given_the_lead_its_pace_needs() {
    for fps in [60.0, 10.0, 5.0, 4.0] {
        let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
        let me = rig.join(Shape::clean(50.0));
        rig.pages[me].every = 1.0 / fps;
        rig.held = Box::new(|seat, newest| wander(newest, seat));
        rig.ticks(300);
        let stood = rig.pages[me].stood_in();
        rig.ticks(900);
        let (stood, lead) = (rig.pages[me].stood_in() - stood, rig.pages[me].client.health().lead);
        println!("{fps} frames a second: {stood} of 900 ticks stood in, a lead of {lead:.1} ticks");
        assert_eq!(stood, 0, "{fps} frames a second: {stood} ticks stood in");
        // The way up, two in hand, and the ticks a frame of its is long.
        assert!(f64::from(lead) > 1.5 + 2.0 + 30.0 / fps - 1.5, "{fps} frames a second: a lead of {lead}");
    }
}

/// Ticks stood in for a page at 60 frames a second over `ms` each way, in the first ten seconds
/// and the twenty after of thirty in which `fault` is done every `every` ticks; and the most
/// lead it had over the way up (s). The mean of eight seeds.
fn recurring(ms: f32, every: u32, fault: impl Fn(&mut Rig<Toy>, usize)) -> (f64, f64, f64) {
    let (mut first, mut rest, mut most) = (0.0, 0.0, 0.0f64);
    for seed in 1..=8 {
        let mut rig = Rig::new(Room::<Toy>::new(7, true), seed);
        let me = rig.join(Shape::clean(ms));
        rig.pages[me].shift(seed as f64 * 0.0037 % 0.016);
        rig.held = Box::new(|seat, newest| wander(newest, seat));
        rig.ticks(300);
        let mut stood = [rig.pages[me].stood_in(); 3];
        for k in 0..900 {
            if k % every == 0 {
                fault(&mut rig, me);
            }
            rig.tick();
            stood[1 + usize::from(k >= 300)] = rig.pages[me].stood_in();
            let h = rig.pages[me].client.health();
            most = most.max(f64::from(h.lead) / 30.0 - f64::from(h.rtt_ms) / 2000.0);
        }
        first += (stood[1] - stood[0]) as f64 / 8.0;
        rest += (stood[2] - stood[1]) as f64 / 8.0;
    }
    (first, rest, most)
}

/// A way up that holds everything for a third of a second or a little more, again and again, is
/// one a lead covers: the most there is, is half a second over the way up. So what the server
/// says it was short of then is weighed, and fewer ticks are stood in for than when it was let
/// go as input that was not coming. (Then, 63 ticks of 900 for 0.3 s every two seconds and 108
/// for 0.4 s; 45 and 65 before the lead was steered by time at all, which these are held to.)
#[test]
fn a_way_up_that_stalls_within_what_a_lead_covers_is_covered() {
    for (secs, at_most) in [(0.3, 45.0), (0.4, 65.0)] {
        let (first, rest, most) = recurring(40.0, 60, |rig, me| {
            let now = rig.now;
            rig.pages[me].up.stall(now, secs);
        });
        println!(
            "the way up stalls {secs} s every 2 s: {:.1} ticks of 900 stood in for, a lead of {most:.2} s over the way up at most",
            first + rest
        );
        assert!(first + rest <= at_most, "{secs} s: {} ticks stood in for", first + rest);
        assert!(most <= 0.5 + 0.02, "{secs} s: a lead of {most} s");
    }
}

/// The twin: a way up that holds everything for longer than any lead is has the lead no higher
/// for it than the most there is, and back where it rested within seconds of the last.
#[test]
fn a_way_up_that_stalls_for_longer_than_a_lead_is_raises_it_no_further_than_the_most() {
    for secs in [1.0, 2.0] {
        let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
        let me = rig.join(Shape::clean(40.0));
        rig.held = Box::new(|seat, newest| wander(newest, seat));
        rig.ticks(300);
        let (rested, went) = (rig.pages[me].client.health().lead, rig.now);
        rig.pages[me].up.stall(went, secs);
        let (mut most, mut back) = (rested, 0.0);
        while rig.now < went + secs + 10.0 {
            rig.tick();
            let lead = rig.pages[me].client.health().lead;
            most = most.max(lead);
            if lead > rested + 2.0 {
                back = rig.now - went - secs;
            }
        }
        println!(
            "the way up stalled {secs} s: the lead went from {rested:.1} to {most:.1} ticks, and was back {back:.1} s after"
        );
        assert!(most <= 1.2 + 15.0 + 0.1, "{secs} s: a lead of {most} ticks");
        assert!(back <= 3.5, "{secs} s: the lead took {back} s to come back");
        assert_eq!(rig.room.who(rig.pages[me].seat), Some(Who::Person));
    }
}
