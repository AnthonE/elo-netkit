//! What a page does about time when the server's moves: input that goes on whatever it does.

mod rig;

use netkit_room::Room;
use netkit_room::toy::{Toy, wander};
use rig::{Did, Rig, Shape};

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
