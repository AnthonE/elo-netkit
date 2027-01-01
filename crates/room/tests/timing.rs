//! What a page is told of time, and what it does when the server's moves: the round trip it
//! reads in a room that has only just been made, and input that goes on whatever the server's
//! time does.

mod rig;

use std::collections::VecDeque;

use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{Push, Toy, wander};
use netkit_sim::Record;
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
