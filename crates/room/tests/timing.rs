//! What a page is told of time, and what it does when it is told nothing: the round trip it
//! reads in a room that has only just been made, the player's own prediction when no word of
//! them comes for a long while, and input that goes on whatever the server's time does.

mod rig;

use std::collections::VecDeque;

use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{HALF, Push, Toy, Walkers, wander};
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
/// as a matter of course, and is given the lead that takes, on a short line as on a long one,
/// and whether it can stamp a datagram as it lands or only when a frame of its reads it. What is
/// asked is what the server says it stood in for, and that the newest input is one the server
/// has yet to step. (With the lead so short that the page had made no input for the tick a
/// report was of, no report was weighed, and of a burst read in one instant only the first
/// counted: at five and six frames a second over 100 ms there and back, stamped when read,
/// every tick was stood in for, for good, with the page's newest input behind the server.)
#[test]
fn a_page_that_is_always_slow_is_given_the_lead_its_pace_needs() {
    for ms in [2.0, 10.0, 25.0, 50.0] {
        for read in [false, true] {
            let mut line =
                format!("{ms:>2} ms each way, stamped {}:", if read { "when read  " } else { "as it lands" });
            for fps in [60.0, 10.0, 8.0, 6.0, 5.0, 4.0] {
                let (mut stood, mut ahead, mut n) = (0.0, f64::MAX, 0.0);
                for seed in 1..=4 {
                    let mut rig = Rig::new(Room::<Toy>::new(7, true), seed);
                    let me = rig.join(Shape::clean(ms));
                    (rig.pages[me].every, rig.pages[me].stamp_read) = (1.0 / fps, read);
                    // (Where in a tick its frames fall.)
                    rig.pages[me].shift(seed as f64 * 0.0037);
                    rig.held = Box::new(|seat, newest| wander(newest, seat));
                    rig.ticks(300);
                    for _ in 0..600 {
                        rig.tick();
                        let c = &rig.pages[me].client;
                        stood += f64::from(c.health().missed);
                        ahead = ahead.min(f64::from(c.ticks().1) - rig.server_now());
                        n += 1.0;
                    }
                }
                line += &format!("  {fps} fps {:.1} of 30, {ahead:.1} ahead", stood / n);
                assert_eq!(stood, 0.0, "{ms} ms, {fps} frames a second, read {read}: stood in for");
                assert!(ahead > 0.0, "{ms} ms, {fps} frames a second, read {read}: {ahead} ahead");
            }
            println!("{line}");
        }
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

/// A page that stumbles again and again (a collector, a shader built, a phone with much else to
/// do) is one whose pace that is: from the second stumble the lead goes to cover them, and once
/// it has the server stands in for no more than it did when every stop raised the lead. (Every
/// stumble was forgiven as a stop is, so the lead never moved and each one cost its ticks for as
/// long as they went on: on 100 ms there and back, 60 ticks of 900 for 100 ms twice a second,
/// 113 for 120 ms and 120 for 200 ms every second, the last twenty seconds as the first ten.)
/// Its twin is a page that stopped once, whose first stumble this is:
/// `a_page_that_stopped_is_aimed_where_it_was_a_second_after_it_is_back`.
#[test]
fn a_page_that_stumbles_again_and_again_is_given_the_lead_that_covers_it() {
    // The line each way (ms), the stumble (s), every so many ticks; stood in for at most, in the
    // first ten seconds and in the next twenty.
    for (ms, secs, every, learning, after) in [
        (50.0, 0.08, 12, 1.0, 0.0),
        (50.0, 0.1, 15, 3.0, 0.0),
        (50.0, 0.12, 15, 5.0, 0.0),
        (50.0, 0.15, 30, 5.0, 0.0),
        (50.0, 0.2, 30, 9.0, 0.0),
        (50.0, 0.2, 60, 12.0, 10.0),
        (10.0, 0.12, 15, 3.0, 0.0),
        (150.0, 0.2, 30, 9.0, 0.0),
        (150.0, 0.3, 60, 19.0, 20.0),
    ] {
        let (first, rest, most) = recurring(ms, every, |rig, me| {
            let now = rig.now;
            rig.pages[me].freeze(now, secs);
        });
        println!(
            "{ms} ms each way, {secs} s every {every} ticks: {first:.1} ticks stood in for in 10 s, {rest:.1} in the 20 s after, a lead of {most:.2} s over the way up at most"
        );
        assert!(first <= learning, "{ms} ms, {secs} s every {every}: {first} stood in for at first");
        assert!(rest <= after, "{ms} ms, {secs} s every {every}: {rest} stood in for after");
        assert!(most <= 0.5 + 0.02, "{ms} ms, {secs} s every {every}: a lead of {most} s");
    }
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

/// What a player feels of a line that changes under them.
#[derive(Debug)]
struct Felt {
    /// Ticks the server stood in for them.
    stood: usize,
    /// Frames their own figure stood still in while they pushed, the most it moved in one (in
    /// sixtieths of a second's walk), and the least its time moved (as a share of time's pace).
    still: u32,
    moved: f64,
    pace: f64,
    /// The worst correction, the most the view was behind the newest snapshot the page had
    /// (ticks), and the most the lead went over where it rested (ticks).
    corrected: f32,
    behind: f64,
    lead: f32,
}

/// A player at `R` ticks a second on a clean line of `ms` each way, at rest after ten seconds:
/// `fault` is called before every step of the twenty that follow, with the seconds since.
fn felt<const R: u32>(ms: f32, fault: impl Fn(&mut Rig<Walkers<R>>, usize, f64)) -> Felt {
    let mut rig = Rig::new(Room::<Walkers<R>>::new(7, true), 1);
    let me = rig.join(Shape::clean(ms));
    rig.held = Box::new(|seat, newest| wander(newest * 30 / R, seat));
    rig.ticks(10 * R);
    let (went, stood, rested) = (rig.now, rig.pages[me].stood_in(), rig.pages[me].client.health().lead);
    let mut f =
        Felt { stood: 0, still: 0, moved: 0.0, pace: f64::MAX, corrected: 0.0, behind: 0.0, lead: 0.0 };
    let mut last = None::<(f64, f64, f32, f32)>;
    while rig.now < went + 20.0 {
        let t = rig.now - went;
        fault(&mut rig, me, t);
        if rig.step() != Did::Frame(me) {
            continue;
        }
        let (now, c) = (rig.now, &rig.pages[me].client);
        let (own, is, h) = (c.clock().own_tick(now), c.me(now).expect("told where they are"), c.health());
        if let Some((then, was, x, y)) = last {
            let walked = f64::from((is.x - x).hypot(is.y - y)) * 10.0;
            let free = [x, y, is.x, is.y].iter().all(|v| v.abs() < HALF - 1.0);
            f.still += u32::from(free && walked < 0.1);
            f.moved = f.moved.max(walked);
            f.pace = f.pace.min((own - was) / ((now - then) * f64::from(R)));
        }
        last = Some((now, own, is.x, is.y));
        f.corrected = f.corrected.max(h.correction);
        f.behind = f.behind.max(f64::from(c.ticks().0) - c.clock().view_tick(now));
        f.lead = f.lead.max(h.lead - rested);
    }
    f.stood = rig.pages[me].stood_in() - stood;
    assert_eq!(rig.room.who(rig.pages[me].seat), Some(Who::Person));
    f
}

/// A way down that takes a second for three seconds and is then as quick as it was (a route
/// that went and came back): every snapshot is far late and then far early. The server's time
/// is found again at once, and the input's and the view's go there at once, where easing them
/// there left the player stood in for and standing still on their own page, and everyone else
/// drawn a second late for two more. Nor is the lead left high for what was said meanwhile.
#[test]
fn a_line_that_was_slow_for_a_while_is_as_it_was_once_it_is_quick_again() {
    let f = felt::<30>(20.0, |rig, me, t| {
        rig.pages[me].down.shape = Shape::clean(if (1.0..4.0).contains(&t) { 1000.0 } else { 20.0 });
    });
    println!("the way down a second long for three: {f:?}");
    assert!(f.stood <= 50 && f.still <= 5, "{f:?}");
    assert!(f.corrected <= 1.0 && f.behind <= 3.0, "{f:?}");
    assert!(f.lead <= 7.0, "{f:?}");
}

/// The same at 60 ticks a second and 80 ms each way: the input's time is put somewhere at once
/// as the line comes back, and what the server said of the ticks before is not the lead's to
/// answer for, nor is what it says while the input's time is on its way there. (Weighed, the lead
/// went 15 ticks over its rest where it now goes 10, 111 ticks were stood in for where 109 are,
/// and the player's own figure was still for 18 frames where it is for 15.)
#[test]
fn a_lead_is_not_raised_for_what_was_said_before_the_inputs_time_was_put_elsewhere() {
    let f = felt::<60>(80.0, |rig, me, t| {
        rig.pages[me].down.shape = Shape::clean(if (1.0..4.0).contains(&t) { 1000.0 } else { 80.0 });
    });
    println!("80 ms, the way down a second long for three, at 60 ticks a second: {f:?}");
    assert!(f.lead <= 11.0 && f.stood <= 109 && f.still <= 15, "{f:?}");
}

/// A way down that got 0.4 s shorter at once leaves the lead with more than it needs: it is
/// given back at a pace the player's own figure does not show.
#[test]
fn a_lead_is_given_back_at_a_pace_a_player_does_not_see() {
    let f = felt::<30>(400.0, |rig, me, t| {
        if t >= 1.0 {
            rig.pages[me].down.shape = Shape::clean(10.0);
        }
    });
    println!("the way down from 400 ms to 10: {f:?}");
    assert!(f.pace >= 0.88 && f.stood == 0 && f.still == 0, "{f:?}");
}

/// A page that stops for longer than a packet carries input for, and not so long that it
/// starts afresh, makes the newest ticks a packet has room for: the ticks before them the
/// server stood in for, and the page says what it did then, not what was held. (Predicted as
/// held, 0.4 s at 60 ticks a second was a correction of 1.4 and twice the walk in one frame.)
#[test]
fn a_stumble_longer_than_a_packet_carries_is_predicted_as_the_server_stood_in() {
    let f = felt::<60>(40.0, |rig, me, t| {
        if (1.0..1.0 + 1.0 / 240.0).contains(&t) {
            let now = rig.now;
            rig.pages[me].freeze(now, 0.4);
        }
    });
    println!("a page at 60 ticks a second stopped 0.4 s: {f:?}");
    assert!(f.corrected <= 0.3 && f.moved <= 13.0, "{f:?}");
}

/// The lead is never more than the server keeps input ahead for, whatever a tick is: at 240 a
/// second half a second is 120 ticks, and input that far ahead is refused. (A line that got
/// quicker at once left such a player stood in for from then on.)
#[test]
fn a_lead_is_no_more_ticks_than_the_server_keeps_at_any_rate() {
    let f = felt::<240>(400.0, |rig, me, t| {
        if t >= 1.0 {
            rig.pages[me].line(Shape::clean(10.0));
        }
    });
    println!("400 ms each way to 10 at 240 ticks a second: {f:?}");
    assert!(f.stood <= 100, "{f:?}");
}

/// A player who joins over a long line has the lead it takes from the first round trip timed:
/// their first input is there 1.2 s after they are seated at 300 ms each way, where a lead
/// raised only as the server ran short had it there 0.3 s later.
#[test]
fn a_player_on_a_far_line_is_heard_as_soon_as_the_line_allows() {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    let me = rig.join(Shape::clean(300.0));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(150);
    let p = &rig.pages[me];
    let unheard = 150 - p.early.len();
    println!("300 ms each way: the first input landed {unheard} ticks in, {} stood in since", p.stood_in());
    assert!(unheard <= 40 && p.stood_in() == 0, "{unheard} ticks, {} stood in", p.stood_in());
}

/// Everyone else is drawn no further behind the newest snapshot than a page keeps records to
/// draw between, whatever a tick is and however unevenly snapshots are read. A page at four
/// frames a second reads sixty at once at 240 ticks a second, each stamped as it is read: all
/// it knows of is drawn in every frame. (Kept back by the unevenness alone, things were
/// missing from some.)
#[test]
fn what_a_slow_page_knows_of_is_drawn_at_any_rate() {
    let mut rig = Rig::new(Room::<Walkers<240>>::new(7, true), 1);
    let me = rig.join(Shape::lossy(60.0, 40.0, 0.02));
    (rig.pages[me].stamp_read, rig.pages[me].every) = (true, 0.25);
    rig.held = Box::new(|seat, newest| wander(newest / 8, seat));
    rig.ticks(10 * 240);
    let (went, mut frames, mut short) = (rig.now, 0, 0);
    while rig.now < went + 30.0 {
        if rig.step() == Did::Frame(me) {
            let c = &rig.pages[me].client;
            frames += 1;
            // (One or two it has only just heard of are not yet there to draw.)
            short += u32::from(c.things(rig.now).count() + 2 < c.newest_things().count());
        }
    }
    println!("four frames a second at 240 ticks: things missing from {short} of {frames} frames");
    assert_eq!(short, 0, "of {frames} frames");
}

/// Nor are they drawn further behind in time for a page's pace: a page at four frames a second
/// reads snapshots seven or eight at once, which is unevenness of its own making, and at 30
/// ticks a second on a clean line of 40 ms everyone else is a third of a second behind the
/// server, as events are. (Bounded in records alone, they were half a second behind, and no
/// more of them drawn for it.)
#[test]
fn a_slow_page_draws_everyone_else_no_later_for_its_pace() {
    let mut rig = Rig::new(Room::<Walkers<30>>::new(7, true), 1);
    let me = rig.join(Shape::clean(40.0));
    (rig.pages[me].stamp_read, rig.pages[me].every) = (true, 0.25);
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(10 * 30);
    let (went, mut frames, mut short, mut behind) = (rig.now, 0, 0, 0.0);
    while rig.now < went + 60.0 {
        if rig.step() == Did::Frame(me) {
            let c = &rig.pages[me].client;
            frames += 1;
            short += u32::from(c.things(rig.now).count() + 2 < c.newest_things().count());
            behind += (rig.server_now() - c.clock().view_tick(rig.now)) / 30.0 * 1000.0;
        }
    }
    let behind = behind / f64::from(frames);
    println!(
        "four frames a second at 30 ticks: others drawn {behind:.0} ms behind the server, things missing from {short} of {frames} frames"
    );
    assert!(behind <= 400.0 && short == 0, "{behind} ms, {short} of {frames} frames");
}

/// A way down that grew a second longer at once and stays so for fifteen: no wait of the room's
/// making, but nothing the room hears tells it from one, so the player is behind. Each tick they
/// are stood in for is sent all the same while their page aims again, for two seconds; after
/// that they are sent one tick in four like anyone behind. What that costs them is held here:
/// 160 ticks stood in for where sent every tick it was 138, and put right by 1.13 at once where
/// it was 0.41 (four ticks' walk told together); at 60 ticks a second 242 for 240, and 0.57 for
/// 0.14. Nothing of theirs stands still for it, and the lead goes no further.
#[test]
fn a_way_down_a_second_longer_for_a_long_while_costs_a_player_little_for_being_sent_less() {
    let f = felt::<30>(20.0, |rig, me, t| {
        rig.pages[me].down.shape = Shape::clean(if (1.0..16.0).contains(&t) { 1000.0 } else { 20.0 });
    });
    println!("the way down a second long for fifteen: {f:?}");
    assert!(f.stood <= 160 && f.still <= 3 && f.corrected <= 1.2 && f.lead <= 22.5, "{f:?}");
    let f = felt::<60>(80.0, |rig, me, t| {
        rig.pages[me].down.shape = Shape::clean(if (1.0..16.0).contains(&t) { 1000.0 } else { 80.0 });
    });
    println!("80 ms, the same at 60 ticks a second: {f:?}");
    assert!(f.stood <= 242 && f.still <= 15 && f.corrected <= 0.6 && f.lead <= 45.0, "{f:?}");
}
