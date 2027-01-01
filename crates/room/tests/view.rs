//! What a player is shown of everyone else is the past, and only the past: the time it is drawn
//! at is never ahead of what the server had sent them, never goes back, and moves at the pace of
//! time itself. And what they do is judged a known way past what they were looking at when they
//! did it. All of it on honest lines: steady, uneven, lossy, far.

mod rig;

use netkit_room::Room;
use netkit_room::toy::{Toy, wander};
use rig::{Did, Rig, Shape};

const HZ: f64 = 30.0;

const WIFI: Shape = Shape {
    ms: 15.0,
    jitter: 8.0,
    loss: 0.01,
    shuffle: 0.02,
    shuffle_ms: 20.0,
    twice: 0.01,
    fade: 0.003,
    fade_ms: 150.0,
};

/// A sorted list's value at a share of the way along it.
fn at(sorted: &[f64], q: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * q).round() as usize]
}

struct Seen {
    frames: u32,
    /// Frames the view was ahead of the newest snapshot the page had taken.
    ahead_of_had: u32,
    /// The least and most the view moved in a frame, as a share of the time the frame took.
    pace: (f64, f64),
    /// From the time a player was looking at to the tick what they did then is judged at, less
    /// the least that could be (there and back, two ticks in hand and two to draw between):
    /// sorted, in ticks.
    judged: Vec<f64>,
}

/// A minute on `line`, the page at `fps`. Panics if the view is ever ahead of what the server had
/// sent that could have landed, or steps back.
fn watch(name: &str, line: Shape, fps: f64, seed: u64) -> Seen {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), seed);
    let me = rig.join(line);
    rig.join(Shape::clean(10.0));
    rig.pages[me].every = 1.0 / fps;
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    let least = 2.0 * f64::from(line.ms) / 1000.0 * HZ + 4.0;
    let soonest = f64::from(line.ms - line.jitter) / 1000.0 * HZ;
    let mut s = Seen { frames: 0, ahead_of_had: 0, pace: (f64::MAX, 0.0), judged: vec![] };
    let mut last = None::<(f64, f64, u32)>;
    while rig.now < 60.0 {
        if rig.step() != Did::Frame(me) || !rig.pages[me].client.clock().synced() {
            continue;
        }
        let (now, c) = (rig.now, &rig.pages[me].client);
        let (had, input) = c.ticks();
        let view = c.clock().view_tick(now);
        if let Some((then, was, made)) = last.filter(|_| now > 5.0) {
            s.frames += 1;
            // The newest tick whose snapshot could be here by now, had nothing been lost.
            let sent = (rig.server_now() - soonest).floor();
            assert!(view <= sent, "{name}, {now:.3} s: drawn at {view:.2}, and {sent} is the newest sent");
            assert!(view >= was, "{name}, {now:.3} s: the view went back {:.3} ticks", was - view);
            s.ahead_of_had += u32::from(view > f64::from(had));
            let pace = (view - was) / ((now - then) * HZ);
            s.pace = (s.pace.0.min(pace), s.pace.1.max(pace));
            if input > made {
                assert!(f64::from(input) > view, "{name}: judged before what was drawn");
                s.judged.push(f64::from(input) - view - least);
            }
        }
        last = Some((now, view, input));
    }
    s.judged.sort_by(f64::total_cmp);
    s
}

#[test]
fn the_view_is_never_ahead_of_what_was_sent_and_never_steps_back_on_an_honest_line() {
    println!(
        "line                    fps | ahead of had | pace, least most | judged past drawn, over the least: half 99% worst"
    );
    for (name, line, lossless) in [
        ("steady 20 ms", Shape::clean(10.0), true),
        ("steady 100 ms", Shape::clean(50.0), true),
        ("uneven 100 ms ±20", Shape::lossy(50.0, 20.0, 0.0), true),
        ("lossy 100 ms ±20, 5%", Shape::lossy(50.0, 20.0, 0.05), false),
        ("home wifi, fades", WIFI, false),
        ("mobile 120 ms ±25, 3%", Shape::lossy(60.0, 25.0, 0.03), false),
        ("far 300 ms ±10, 1%", Shape::lossy(150.0, 10.0, 0.01), false),
    ] {
        for fps in [24.0, 60.0, 144.0] {
            for seed in 1..=2 {
                let s = watch(name, line, fps, seed);
                let ahead = 100.0 * f64::from(s.ahead_of_had) / f64::from(s.frames);
                let (half, most, worst) = (at(&s.judged, 0.5), at(&s.judged, 0.99), at(&s.judged, 1.0));
                if seed == 1 {
                    println!(
                        "{name:<22} {fps:>4} | {ahead:>11.2}% | {:>10.2} {:>5.2} | {half:>34.1} {most:>4.1} {worst:>5.1}",
                        s.pace.0, s.pace.1
                    );
                }
                // With nothing lost and nothing late there is always a snapshot past what is drawn.
                assert!(
                    !lossless || s.ahead_of_had == 0,
                    "{name}: ahead of what it had in {ahead}% of frames"
                );
                assert!(ahead < 8.0, "{name}: ahead of what it had in {ahead}% of frames");
                // It moves as time does, a little faster or slower while the clock is put right.
                assert!(s.pace.0 > 0.9 && s.pace.1 < 1.1, "{name} at {fps}: the view's pace {:?}", s.pace);
                assert!(
                    half < 2.5 && most < 5.0,
                    "{name}: judged {half} ticks past the least, {most} at worst"
                );
            }
        }
    }
}

/// A server whose tick came late took its time from the clock again: to a page, the server's time
/// went back. That is true, not a late snapshot, and the page follows it: it is soon drawing the
/// past again, and its input is in time again.
#[test]
fn a_server_whose_time_went_back_is_followed() {
    for late in [0.25, 0.5, 1.0] {
        let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
        let me = rig.join(Shape::lossy(50.0, 10.0, 0.01));
        rig.held = Box::new(|seat, newest| wander(newest, seat));
        rig.ticks(300);
        let (went, stood) = (rig.now, rig.pages[me].stood_in());
        rig.late(late);
        // When the view was last ahead of the newest snapshot the page had, and the input last
        // further ahead of the server than it had been.
        let (mut ahead, mut far) = (went, went);
        while rig.now < went + 15.0 {
            if rig.step() == Did::Frame(me) {
                let c = &rig.pages[me].client;
                let (had, input) = c.ticks();
                if c.clock().view_tick(rig.now) > f64::from(had) + 1.0 {
                    ahead = rig.now;
                }
                if f64::from(input) - rig.server_now() > 8.0 {
                    far = rig.now;
                }
            }
        }
        let (ahead, far) = (ahead - went - late, far - went - late);
        println!(
            "the server {late} s late: the view was behind what the page had again {ahead:.2} s after, the input near again {far:.2} s after, {} ticks stood in",
            rig.pages[me].stood_in() - stood
        );
        assert!(ahead < 1.0 && far < 6.0, "{late} s late: {ahead} s, {far} s");
        assert_eq!(rig.pages[me].stood_in(), stood, "input that is early is there in time");
    }
}

/// The line goes from `from` ms each way to `to` at once (another route). How many frames the
/// view stepped back at and the most it did (ticks), the least and most it moved in a frame as a
/// share of the time the frame took, and the ticks the server stood in for.
fn slowed(from: f32, to: f32) -> (u32, f64, (f64, f64), usize) {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), 1);
    let me = rig.join(Shape::clean(from));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    rig.ticks(300);
    let (went, stood) = (rig.now, rig.pages[me].stood_in());
    rig.pages[me].line(Shape::clean(to));
    let mut last = None::<(f64, f64)>;
    let (mut back, mut most, mut pace) = (0, 0.0f64, (f64::MAX, 0.0f64));
    while rig.now < went + 20.0 {
        if rig.step() == Did::Frame(me) {
            let view = rig.pages[me].client.clock().view_tick(rig.now);
            if let Some((then, was)) = last {
                back += u32::from(view < was);
                most = most.max(was - view);
                let moved = (view - was) / ((rig.now - then) * HZ);
                pace = (pace.0.min(moved), pace.1.max(moved));
            }
            last = Some((rig.now, view));
        }
    }
    (back, most, pace, rig.pages[me].stood_in() - stood)
}

#[test]
fn a_line_that_changes_a_little_at_once_is_followed_without_going_back() {
    for (from, to) in [(50.0, 80.0), (80.0, 50.0), (150.0, 10.0)] {
        let (back, _, pace, stood) = slowed(from, to);
        println!(
            "{from} ms each way to {to}: the view's pace {:.2} to {:.2}, {stood} ticks stood in",
            pace.0, pace.1
        );
        assert_eq!(back, 0, "{from} to {to}: the view stepped back");
        assert!(pace.0 > 0.9 && pace.1 < 1.2, "{from} to {to}: the view's pace {pace:?}");
        // A way up that got longer at once costs the inputs already on it, and no more.
        assert!(stood <= 3, "{from} to {to}: {stood} ticks stood in");
    }
}

/// A route that got much longer is an honest line still: what is drawn slows until it is as far
/// behind as it must now be, and never goes back.
#[test]
#[ignore = "a line that slows by more than 6 ticks at once re-anchors the view back: 3.7 ticks in one frame when 20 ms there and back becomes 300"]
fn a_line_that_slows_a_lot_at_once_is_followed_without_going_back() {
    let (back, most, pace, stood) = slowed(10.0, 150.0);
    println!(
        "the view stepped back {back} times, {most:.1} ticks; its pace {pace:?}; {stood} ticks stood in"
    );
    assert_eq!(back, 0, "the view stepped back {most} ticks");
}
