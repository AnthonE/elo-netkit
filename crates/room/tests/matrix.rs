//! Named lines against what a player feels on them: one table, printed, and the bounds the kit
//! meets on each held to it. A player on each line shares a room of bots with one on a good
//! wire, who does something twice a second for everyone to hear of.
//!
//! What is measured, each against the rig's own knowledge of the server's time:
//! - corrections: how far the player was put right, summed over what is drawn of them;
//! - inputs: ticks the server stood in for, and how early the rest were in its hands;
//! - the lead: how far ahead of the server the player's newest input is, against the least that
//!   would do (the way up and two ticks in hand), and how long after a fault it is back;
//! - the view: how far behind the server everyone else is drawn, against the least that would do
//!   (the way down and two ticks to draw between), and whether it ever stepped back;
//! - events: from the step that told one to the frame it was heard at;
//! - bytes a second each way.
//!
//! Where the kit does not yet do what it should, the bound is written as it should be in a test
//! of its own, ignored with the defect named: see the end.

mod rig;

use netkit_room::toy::{Pick, Toy, wander};
use netkit_room::{Room, Stats};
use netkit_sim::Who;
use rig::{Did, Rig, Shape};

const HZ: f64 = 30.0;
/// The match settles, is measured at rest, and then the fault comes (s).
const REST: f64 = 10.0;
const FAULT: f64 = 20.0;
const END: f64 = 50.0;
/// The lead or the view is back when it stays this near where it rested (ticks).
const NEAR: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    None,
    /// The line is down both ways for so long.
    Tunnel(f64),
    /// The page does not run for so long, and reads what queued when it is back.
    Freeze(f64),
    /// The page is out of view for so long: it takes what comes and sends nothing.
    Hide(f64),
    /// The way down holds everything for so long and lets it land at once.
    Stall(f64),
}

impl Fault {
    fn secs(self) -> f64 {
        match self {
            Fault::None => 0.0,
            Fault::Tunnel(s) | Fault::Freeze(s) | Fault::Hide(s) | Fault::Stall(s) => s,
        }
    }
}

const GOOD: Shape = Shape::lossy(10.0, 1.0, 0.0);
/// 30 ms there and back, uneven, a datagram in a hundred lost, a few late or doubled, and every
/// ten seconds or so a fade of 150 ms each way.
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
/// 120 ms there and back, very uneven, three in a hundred lost.
const MOBILE: Shape = Shape::lossy(60.0, 25.0, 0.03);
const FAR: Shape = Shape::lossy(150.0, 10.0, 0.01);
/// 100 ms there and back and nothing else: what is wrong on it is the fault's alone.
const STEADY: Shape = Shape::clean(50.0);

/// A sorted list's value at a share of the way along it.
fn at(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() { f64::NAN } else { sorted[((sorted.len() - 1) as f64 * q).round() as usize] }
}

fn sorted(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(f64::total_cmp);
    v
}

/// One of the two that are steered, as it was at every frame.
#[derive(Default)]
struct Course {
    /// When, and how far from the least that would do (ticks).
    seen: Vec<(f64, f64)>,
}

impl Course {
    fn rest(&self) -> f64 {
        at(&sorted(self.seen.iter().filter(|s| (REST..FAULT).contains(&s.0)).map(|s| s.1).collect()), 0.5)
    }

    /// The furthest it was from where it rested, from `since` on.
    fn furthest(&self, since: f64) -> f64 {
        let rest = self.rest();
        self.seen
            .iter()
            .filter(|s| s.0 >= since)
            .map(|s| s.1 - rest)
            .fold(0.0, |a: f64, d| if d.abs() > a.abs() { d } else { a })
    }

    /// Seconds after `since` until it was near where it rested for good.
    fn back(&self, since: f64) -> f64 {
        let rest = self.rest();
        let last = self.seen.iter().rev().find(|s| (s.1 - rest).abs() > NEAR).map_or(0.0, |s| s.0);
        (last - since).max(0.0)
    }
}

struct Measured {
    name: &'static str,
    fault: Fault,
    corrections: Vec<f64>,
    /// Ticks stood in for: at rest, and from the fault on; and how long after the fault the last.
    stood_rest: usize,
    stood_after: usize,
    stood_until: f64,
    /// How early inputs were at rest (ms), sorted.
    early: Vec<f64>,
    lead: Course,
    view: Course,
    /// The server's time as the page has it, less what it was (ticks).
    clock: Course,
    /// Frames the view stepped back at, and the most it did (ticks).
    view_back: (u32, f64),
    /// Frames the view was ahead of the newest snapshot taken, of all.
    view_ahead: (u32, u32),
    /// Told to heard (ms), sorted; and those never heard.
    events: Vec<f64>,
    unheard: u32,
    missed: u32,
    /// Bytes a second each way, and the biggest datagram.
    down: f64,
    up: f64,
    biggest: usize,
    stats: Stats,
    seated: bool,
    refused: u64,
}

fn measure(name: &'static str, line: Shape, fault: Fault, seed: u64) -> Measured {
    let mut rig = Rig::new(Room::<Toy>::new(7, true), seed);
    let (me, other) = (rig.join(line), rig.join(GOOD));
    rig.held = Box::new(|seat, newest| wander(newest, seat));
    let ideal_lead = f64::from(line.ms) / 1000.0 * HZ + 2.0;
    let ideal_view = f64::from(line.ms) / 1000.0 * HZ + 2.0;
    let mut m = Measured {
        name,
        fault,
        corrections: vec![],
        stood_rest: 0,
        stood_after: 0,
        stood_until: 0.0,
        early: vec![],
        lead: Course::default(),
        view: Course::default(),
        clock: Course::default(),
        view_back: (0, 0.0),
        view_ahead: (0, 0),
        events: vec![],
        unheard: 0,
        missed: 0,
        down: 0.0,
        up: 0.0,
        biggest: 0,
        stats: Stats::default(),
        seated: false,
        refused: 0,
    };
    // When each pick was told, by its number; and the time of each tick stepped.
    let (mut told, mut picks, mut stepped) = (vec![], 0u32, vec![0.0]);
    let (mut faulted, mut last_view) = (false, None::<f64>);
    while rig.now < END {
        if !faulted && rig.now >= FAULT {
            faulted = true;
            let (now, p) = (rig.now, &mut rig.pages[me]);
            match fault {
                Fault::None => {}
                Fault::Tunnel(s) => {
                    p.down.cut(now, s);
                    p.up.cut(now, s);
                }
                Fault::Freeze(s) => p.freeze(now, s),
                Fault::Hide(s) => p.hide(now, s),
                Fault::Stall(s) => p.down.stall(now, s),
            }
        }
        match rig.step() {
            Did::Tick => {
                stepped.push(rig.now);
                let t = rig.room.tick();
                if t > 90 && t.is_multiple_of(15) && rig.now < END - 3.0 {
                    picks += 1;
                    assert!(rig.pages[other].client.act(Pick { what: picks }), "the witness acts");
                }
                while (told.len() as u32) < rig.room.game().picks {
                    told.push(rig.now);
                }
            }
            Did::Frame(k) if k == me && rig.pages[me].awake() => {
                let (now, server) = (rig.now, rig.server_now());
                let c = &mut rig.pages[me].client;
                while let Some(e) = c.event(now) {
                    m.events.push((now - told[e.what as usize - 1]) * 1000.0);
                }
                if !c.clock().synced() {
                    continue;
                }
                let (snapshot, input) = c.ticks();
                let view = c.clock().view_tick(now);
                m.lead.seen.push((now, f64::from(input) - server - ideal_lead));
                m.view.seen.push((now, server - view - ideal_view));
                m.clock.seen.push((now, c.clock().server_now(now) - server));
                if now >= REST {
                    m.corrections.push(f64::from(c.health().correction));
                    m.view_ahead.0 += u32::from(view > f64::from(snapshot));
                    m.view_ahead.1 += 1;
                    if let Some(was) = last_view.filter(|was| view < *was) {
                        m.view_back = (m.view_back.0 + 1, f64::max(m.view_back.1, was - view));
                    }
                }
                last_view = Some(view);
            }
            Did::Frame(_) => {}
        }
    }
    let p = &rig.pages[me];
    // `early` begins at the first tick the page had input for: line it up with the ticks' times.
    let first = stepped.len() - p.early.len();
    for (e, when) in p.early.iter().zip(&stepped[first..]) {
        match e {
            Some(ms) if (REST..FAULT).contains(when) => m.early.push(f64::from(*ms)),
            None if (REST..FAULT).contains(when) => m.stood_rest += 1,
            None if *when >= FAULT => {
                m.stood_after += 1;
                m.stood_until = (when - FAULT - fault.secs()).max(0.0);
            }
            _ => {}
        }
    }
    m.early = sorted(std::mem::take(&mut m.early));
    m.corrections = sorted(std::mem::take(&mut m.corrections));
    m.unheard = picks - m.events.len() as u32;
    m.events = sorted(std::mem::take(&mut m.events));
    m.missed = p.client.health().events_missed;
    (m.down, m.up) = (p.down.bytes as f64 / END, p.up.bytes as f64 / END);
    m.biggest = p.down.biggest.max(p.up.biggest);
    m.stats = *rig.room.stats();
    m.seated = rig.room.who(p.seat) == Some(Who::Person) && rig.room.game().here[p.seat];
    m.refused = p.refused;
    assert_eq!(rig.room.game().picks, picks, "each act of the witness's once");
    m
}

/// What the kit does on a line today, each at its worst over the seeds with a little to spare: a
/// change that makes any of them worse fails here. (Ticks, but where it says otherwise.)
struct Bounds {
    /// Ticks stood in for at rest, from the fault on, and how long after it the last (s).
    stood: (usize, usize, f64),
    /// The lead at rest over the least that would do; the furthest from that; back within (s).
    lead: (f64, f64, f64),
    view: (f64, f64, f64),
    /// Whether the view may step back, and the share of frames it may be ahead of the newest
    /// snapshot taken (%).
    steps_back: bool,
    ahead: f64,
    /// Half of events within, and the worst (ms).
    events: (f64, f64),
    /// The worst correction.
    correction: f64,
}

struct Line {
    name: &'static str,
    shape: Shape,
    fault: Fault,
    meets: Bounds,
}

const LINES: [Line; 8] = [
    Line {
        name: "good wire",
        shape: GOOD,
        fault: Fault::None,
        meets: Bounds {
            stood: (0, 0, 0.0),
            lead: (1.5, 1.0, 0.0),
            view: (0.3, 0.5, 0.0),
            steps_back: false,
            ahead: 0.0,
            events: (100.0, 100.0),
            correction: 0.0,
        },
    },
    Line {
        name: "home wifi, fades",
        shape: WIFI,
        fault: Fault::None,
        meets: Bounds {
            stood: (8, 20, f64::MAX),
            lead: (4.5, 8.0, f64::MAX),
            view: (0.3, 0.5, 0.0),
            steps_back: false,
            ahead: 4.0,
            events: (100.0, 300.0),
            correction: 1.0,
        },
    },
    Line {
        name: "mobile, 2 s tunnel",
        shape: MOBILE,
        fault: Fault::Tunnel(2.0),
        meets: Bounds {
            stood: (3, 66, 0.5),
            lead: (2.5, 3.5, 6.0),
            view: (0.3, 1.0, 0.0),
            steps_back: false,
            ahead: 8.0,
            events: (160.0, 2_250.0),
            correction: 6.0,
        },
    },
    Line {
        name: "far, 300 ms",
        shape: FAR,
        fault: Fault::None,
        meets: Bounds {
            stood: (2, 2, f64::MAX),
            lead: (2.5, 2.0, f64::MAX),
            view: (0.3, 0.5, 0.0),
            steps_back: false,
            ahead: 2.0,
            events: (250.0, 300.0),
            correction: 0.0,
        },
    },
    Line {
        name: "page frozen 1 s",
        shape: STEADY,
        fault: Fault::Freeze(1.0),
        meets: Bounds {
            stood: (0, 50, 1.0),
            lead: (1.5, 24.0, 6.5),
            view: (0.3, 13.0, 2.5),
            steps_back: false,
            ahead: 1.0,
            events: (150.0, 1_100.0),
            correction: 0.0,
        },
    },
    Line {
        name: "page frozen 5 s",
        shape: STEADY,
        fault: Fault::Freeze(5.0),
        meets: Bounds {
            stood: (0, 320, 6.0),
            lead: (1.5, 170.0, 12.0),
            view: (0.3, 40.0, 4.5),
            steps_back: true,
            ahead: 3.0,
            events: (150.0, 5_100.0),
            correction: 0.0,
        },
    },
    Line {
        name: "page hidden 5 s",
        shape: STEADY,
        fault: Fault::Hide(5.0),
        meets: Bounds {
            stood: (0, 200, 2.0),
            lead: (1.5, 46.0, 8.0),
            view: (0.3, 0.5, 0.0),
            steps_back: false,
            ahead: 0.0,
            events: (150.0, 5_100.0),
            correction: 0.0,
        },
    },
    Line {
        name: "way down stalls 1 s",
        shape: STEADY,
        fault: Fault::Stall(1.0),
        meets: Bounds {
            stood: (0, 0, 0.0),
            lead: (1.5, 9.0, 4.5),
            view: (0.3, 13.0, 2.5),
            steps_back: true,
            ahead: 4.0,
            events: (150.0, 1_100.0),
            correction: 0.0,
        },
    },
];

impl Measured {
    /// When the fault was over.
    fn over(&self) -> f64 {
        FAULT + self.fault.secs()
    }

    /// The counts an honest player never moves, whatever their line or their page.
    fn faults(&self) -> [u64; 7] {
        let s = &self.stats;
        [
            s.malformed,
            s.inputs_ahead,
            s.acts_out_of_window,
            s.acts_deferred,
            s.events_dropped,
            s.event_gaps,
            s.retold_dropped,
        ]
    }

    fn holds(&self, b: &Bounds, seed: u64) {
        let n = format!("{}, seed {seed}", self.name);
        // Nobody is removed, refused or kept from anything for their line or their page.
        assert!(self.seated && self.refused == 0, "{n}: still seated, and every datagram read");
        assert_eq!(self.unheard + self.missed, 0, "{n}: every event heard");
        assert!(self.down < 1_300.0 && self.up < 600.0 && self.biggest < 200, "{n}: {} B/s down", self.down);
        assert_eq!(at(&self.corrections, 0.99), 0.0, "{n}: 99 of 100 snapshots change nothing");
        assert!(at(&self.corrections, 1.0) <= b.correction, "{n}: corrected {}", at(&self.corrections, 1.0));
        let stood = (self.stood_rest, self.stood_after, self.stood_until);
        assert!(
            stood.0 <= b.stood.0 && stood.1 <= b.stood.1 && stood.2 <= b.stood.2,
            "{n}: stood in {stood:?}"
        );
        for (what, c, b) in [("lead", &self.lead, b.lead), ("view", &self.view, b.view)] {
            let (rest, furthest, back) = (c.rest(), c.furthest(FAULT), c.back(self.over()));
            assert!((-0.3..=b.0).contains(&rest), "{n}: the {what} rests {rest} over the least");
            assert!(furthest.abs() <= b.1, "{n}: the {what} went {furthest} from its rest");
            assert!(back <= b.2, "{n}: the {what} took {back} s to come back");
        }
        assert!(b.steps_back || self.view_back.0 == 0, "{n}: the view stepped back {:?}", self.view_back);
        let ahead = 100.0 * f64::from(self.view_ahead.0) / f64::from(self.view_ahead.1);
        assert!(ahead <= b.ahead, "{n}: the view ahead of the newest snapshot in {ahead}% of frames");
        let (half, worst) = (at(&self.events, 0.5), at(&self.events, 1.0));
        assert!(half <= b.events.0 && worst <= b.events.1, "{n}: events {half} ms, at worst {worst}");
    }
}

fn table(rows: &[Measured]) {
    println!(
        "{:<20}| corrected   | stood in          early | lead over least      | view over least      stepped     ahead | clock | events, ms       | bytes/s",
        ""
    );
    println!(
        "{:<20}| p99   worst | rest after till,s 5%,ms | rest furthest back,s | rest furthest back,s back        of had|  off  | half worst  lost | down   up",
        "line"
    );
    for m in rows {
        let secs = |s: f64| if m.fault == Fault::None { "    -".into() } else { format!("{s:5.1}") };
        println!(
            "{:<20}| {:4.2} {:6.2} | {:4} {:5} {} {:7.1} | {:4.1} {:8.1} {} | {:4.1} {:8.1} {} {:2} x {:4.1} {:5.1}% | {:5.1} | {:4.0} {:5.0} {:5} | {:4.0} {:4.0}",
            m.name,
            at(&m.corrections, 0.99),
            at(&m.corrections, 1.0),
            m.stood_rest,
            m.stood_after,
            secs(m.stood_until),
            at(&m.early, 0.05),
            m.lead.rest(),
            m.lead.furthest(FAULT),
            secs(m.lead.back(m.over())),
            m.view.rest(),
            m.view.furthest(FAULT),
            secs(m.view.back(m.over())),
            m.view_back.0,
            m.view_back.1,
            100.0 * f64::from(m.view_ahead.0) / f64::from(m.view_ahead.1.max(1)),
            m.clock.furthest(FAULT),
            at(&m.events, 0.5),
            at(&m.events, 1.0),
            m.unheard + m.missed,
            m.down,
            m.up,
        );
    }
}

/// Every line, and what the kit does on it today. `cargo test --release -p netkit-room --test
/// matrix -- --nocapture` prints the table.
#[test]
fn every_line_is_played_and_none_does_worse_than_it_did() {
    let started = std::time::Instant::now();
    let mut shown = vec![];
    for seed in 1..=8 {
        for l in &LINES {
            let m = measure(l.name, l.shape, l.fault, seed);
            m.holds(&l.meets, seed);
            // A page that stops for five seconds has inputs refused as too far ahead when it is
            // back: its own test below. Nothing else moves a count of a fault on any line.
            if l.fault != Fault::Freeze(5.0) {
                assert_eq!(m.faults(), [0; 7], "{}, seed {seed}: {:?}", l.name, m.stats);
            }
            if seed == 1 {
                shown.push(m);
            }
        }
    }
    println!("ticks, but where it says: 50 s on each line, the fault at 20 s, seed 1 of 8");
    table(&shown);
    println!("the matrix took {:.2} s", started.elapsed().as_secs_f64());
}

/// The twin of every row with a fault in it: whoever shares the room on a good wire feels none
/// of it, and the player with the fault keeps their seat and everything they are owed.
#[test]
fn a_fault_on_one_line_is_nobody_elses() {
    for l in &LINES {
        let mut rig = Rig::new(Room::<Toy>::new(7, true), 2);
        let (me, other) = (rig.join(l.shape), rig.join(GOOD));
        rig.held = Box::new(|seat, newest| wander(newest, seat));
        let mut corrected = 0.0f32;
        while rig.now < 40.0 {
            if rig.now >= 10.0 && rig.pages[me].awake() && rig.room.tick() == 300 {
                let (now, p) = (rig.now, &mut rig.pages[me]);
                match l.fault {
                    Fault::None => {}
                    Fault::Tunnel(s) => {
                        p.down.cut(now, s);
                        p.up.cut(now, s);
                    }
                    Fault::Freeze(s) => p.freeze(now, s),
                    Fault::Hide(s) => p.hide(now, s),
                    Fault::Stall(s) => p.down.stall(now, s),
                }
            }
            if rig.step() == Did::Frame(other) && rig.now > 5.0 {
                corrected = corrected.max(rig.pages[other].client.health().correction);
            }
        }
        let p = &rig.pages[other];
        assert_eq!((p.stood_in(), corrected, p.refused), (0, 0.0, 0), "{}: the other player", l.name);
        assert_eq!(rig.room.who(rig.pages[me].seat), Some(Who::Person), "{}: still seated", l.name);
        assert_eq!(rig.room.people(), 2);
    }
}

// What the kit does not yet do. Each bound is as it should be; each test fails today, and says by
// how much in its `ignore`. Whoever puts the defect right takes the `ignore` off.

/// A page that stopped for a while was not on a slower line: when it is back it should be aimed
/// where it was, not most of a second into the server's future.
#[test]
#[ignore = "a stall winds the input lead: 21.5 ticks over after a page freezes 1 s and 4.9 s to be within 2 of where it was; 42.5 and 6.4 s after 5 s hidden"]
fn a_page_that_stopped_is_aimed_where_it_was_a_second_after_it_is_back() {
    for fault in [Fault::Freeze(0.5), Fault::Freeze(1.0), Fault::Hide(1.0), Fault::Hide(5.0)] {
        let m = measure("stopped", STEADY, fault, 1);
        let (furthest, back) = (m.lead.furthest(FAULT), m.lead.back(m.over()));
        println!("{fault:?}: the lead went {furthest:.1} ticks over and took {back:.1} s to come back");
        assert!(furthest <= 6.0, "{fault:?}: the lead went {furthest} ticks over");
        assert!(back <= 1.0, "{fault:?}: the lead took {back} s to come back");
    }
}

/// Snapshots read late in a burst say when the page read them, not what time it is on the server:
/// after them the page has the server's time as before, and draws everyone as far behind it.
#[test]
#[ignore = "a burst of 15 or more late snapshots re-anchors the clock back: after a 1 s freeze the server's time is 1.4 ticks off and everyone is drawn 11.3 ticks further behind, 1.1 s to be within 2"]
fn a_burst_of_late_snapshots_does_not_drag_the_servers_time_back() {
    for tenths in 4..=12 {
        let fault = Fault::Freeze(f64::from(tenths) / 10.0);
        let m = measure("frozen", STEADY, fault, 1);
        let (clock, view) = (m.clock.furthest(FAULT), m.view.furthest(FAULT));
        println!("{fault:?}: the server's time {clock:.1} ticks off, the view {view:.1} further behind");
        assert!(clock.abs() <= 1.0, "{fault:?}: the server's time is {clock} ticks off");
        assert!(view.abs() <= 2.0, "{fault:?}: the view went {view} ticks from its rest");
    }
}

/// A line that holds everything and lets it go at once is an honest one: nothing a player is
/// shown on it goes back in time.
#[test]
#[ignore = "the view re-anchors backwards after a burst: 10.8 ticks in one frame when the way down stalls 1 s, 3.6 after 0.5 s"]
fn the_view_never_steps_back_after_a_burst() {
    for tenths in 3..=15 {
        let fault = Fault::Stall(f64::from(tenths) / 10.0);
        let m = measure("stalled", STEADY, fault, 1);
        println!(
            "{fault:?}: the view stepped back {} times, {:.1} ticks at most",
            m.view_back.0, m.view_back.1
        );
        assert_eq!(m.view_back.0, 0, "{fault:?}: the view stepped back {} ticks", m.view_back.1);
    }
}

/// A round trip is not the time a datagram waited for its page to read it.
#[test]
#[ignore = "a page frozen 5 s times round trips from when it read what queued: the clock runs 57.1 ticks ahead, the lead 159 over, 5 packets are refused as too far ahead and the view steps back 40.8 ticks"]
fn a_long_freeze_does_not_pass_for_a_long_round_trip() {
    let m = measure("frozen", STEADY, Fault::Freeze(5.0), 1);
    let (clock, lead) = (m.clock.furthest(FAULT), m.lead.furthest(FAULT));
    println!(
        "the server's time {clock:.1} ticks off, the lead {lead:.1} over, {} packets too far ahead, the view back {:.1}",
        m.stats.inputs_ahead, m.view_back.1
    );
    assert_eq!(m.faults(), [0; 7], "{:?}", m.stats);
    assert!(clock.abs() <= 1.0, "the server's time is {clock} ticks off");
    assert!(lead <= 6.0, "the lead went {lead} ticks over");
    assert_eq!(m.view_back.0, 0, "the view stepped back {} ticks", m.view_back.1);
}
