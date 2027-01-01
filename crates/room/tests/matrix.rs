//! Named lines against what a player feels on them: one table, printed, and the bounds the kit
//! meets on each held to it. A player on each line shares a room of bots with one on a good
//! wire, who does something twice a second for everyone to hear of.
//!
//! What is measured, each against the rig's own knowledge of the server's time:
//! - corrections: how far the player was put right, summed over what is drawn of them;
//! - the player's own figure, as drawn while they push: frames it stood still in, the most it
//!   moved in one (in frames' walks), and the most the time it is drawn at went back;
//! - inputs: ticks the server stood in for, and how early the rest were in its hands;
//! - the lead: how far ahead of the server the player's newest input is, against the least that
//!   would do (the way up and two ticks in hand), and how long after a fault it is back;
//! - the view: how far behind the server everyone else is drawn, against the least that would do
//!   (the way down and two ticks to draw between), and whether it ever stepped back;
//! - events: from the step that told one to the frame it was heard at;
//! - bytes a second each way.
//!
//! What the kit once did wrong on these lines (a lead wound up by a page that had stopped, a
//! clock dragged back by what was read late, a view that went back, a figure that stood while its
//! player pushed) has a test of its own at the end. And the game's tick rate is nothing a line
//! should feel: the same lines are played at 20 and at 60 ticks a second and held to the same.

mod rig;

use netkit_room::toy::{HALF, Pick, Toy, Walkers, wander};
use netkit_room::{Room, Stats};
use netkit_sim::{Pcg32, Who};
use rig::{Did, Rig, Shape};

/// The match settles, is measured at rest, and then the fault comes (s).
const REST: f64 = 10.0;
const FAULT: f64 = 20.0;
const END: f64 = 50.0;
/// The lead or the view is back when it stays this near where it rested (ticks).
const NEAR: f64 = 2.0;
/// How long past the newest snapshot it has a view goes on before it waits (s).
const WAITS: f64 = 0.2;
/// What the toy's walker covers in a frame of a page at 60 a second, pushing.
const WALK: f64 = 6.0 / 60.0;

/// The player's own figure as it was drawn, frame by frame, from the match at rest on. A frame
/// after the page was not running is counted as any other: what it shows is what they see.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Own {
    /// Frames it moved less than a tenth of a frame's walk in, pushed and away from the wall.
    still: u32,
    /// The most it moved in a frame, in frames' walks.
    moved: f64,
    /// The most the time it is drawn at went back in a frame (ticks).
    back: f64,
}

impl Own {
    fn within(&self, b: &Own) -> bool {
        self.still <= b.still && self.moved <= b.moved && self.back <= b.back
    }
}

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
    /// From here on the page makes so many frames a second, and stamps a datagram when a frame
    /// of its reads it.
    Slow(f64),
    /// From here on the page does not run for so long, every so long.
    Stumbles(f64, f64),
}

impl Fault {
    fn secs(self) -> f64 {
        match self {
            // (What goes on for good is over at once: nothing is held to coming back from it.)
            Fault::None | Fault::Slow(_) | Fault::Stumbles(..) => 0.0,
            Fault::Tunnel(s) | Fault::Freeze(s) | Fault::Hide(s) | Fault::Stall(s) => s,
        }
    }

    /// Does it to a page at `now`: when it is to be done again.
    fn strike<G: netkit_sim::Game>(self, p: &mut rig::Page<G>, now: f64) -> f64 {
        match self {
            Fault::None => {}
            Fault::Tunnel(s) => {
                p.down.cut(now, s);
                p.up.cut(now, s);
            }
            Fault::Freeze(s) => p.freeze(now, s),
            Fault::Hide(s) => p.hide(now, s),
            Fault::Stall(s) => p.down.stall(now, s),
            Fault::Slow(fps) => (p.every, p.stamp_read) = (1.0 / fps, true),
            Fault::Stumbles(s, every) => {
                p.freeze(now, s);
                return now + every;
            }
        }
        f64::INFINITY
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
        self.back_within(since, NEAR)
    }

    fn back_within(&self, since: f64, near: f64) -> f64 {
        let rest = self.rest();
        let last = self.seen.iter().rev().find(|s| (s.1 - rest).abs() > near).map_or(0.0, |s| s.0);
        (last - since).max(0.0)
    }
}

struct Measured {
    name: &'static str,
    fault: Fault,
    corrections: Vec<f64>,
    own: Own,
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
    /// The game's ticks a second.
    hz: f64,
}

fn measure(name: &'static str, line: Shape, fault: Fault, seed: u64) -> Measured {
    measure_at::<30>(name, line, fault, seed)
}

/// The same with the game at `R` ticks a second. What is measured in ticks is given in thirtieths
/// of a second, which at 30 are ticks: the same line is then held to the same numbers at any rate.
fn measure_at<const R: u32>(name: &'static str, line: Shape, fault: Fault, seed: u64) -> Measured {
    let (hz, unit) = (f64::from(R), 30.0 / f64::from(R));
    let mut rig = Rig::new(Room::<Walkers<R>>::new(7, true), seed);
    let (me, other) = (rig.join(line), rig.join(GOOD));
    // (The stick turns when it does at 30.)
    rig.held = Box::new(|seat, newest| wander(newest * 30 / R, seat));
    // The seed's too: where in a tick the page's frames fall, and where in one the fault comes.
    // A line with no dice of its own is then a different run a seed all the same.
    let mut dice = Pcg32::new(seed, 99);
    rig.pages[me].shift(f64::from(dice.unit()) / 60.0);
    let fault_at = FAULT + f64::from(dice.unit()) / hz;
    let ideal_lead = f64::from(line.ms) / 1000.0 * hz + 2.0;
    let ideal_view = f64::from(line.ms) / 1000.0 * hz + 2.0;
    let mut m = Measured {
        name,
        fault,
        corrections: vec![],
        own: Own::default(),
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
        hz,
    };
    // When each pick was told, by its number; and the time of each tick stepped.
    let (mut told, mut picks, mut stepped) = (vec![], 0u32, vec![0.0]);
    let (mut fault_at, mut last_view, mut last_own) = (fault_at, None::<f64>, None::<(f64, f32, f32)>);
    while rig.now < END {
        if rig.now >= fault_at {
            fault_at = fault.strike(&mut rig.pages[me], rig.now);
        }
        match rig.step() {
            Did::Tick => {
                stepped.push(rig.now);
                let t = rig.room.tick();
                if t > 3 * R && t.is_multiple_of(R / 2) && rig.now < END - 3.0 {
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
                m.lead.seen.push((now, (f64::from(input) - server - ideal_lead) * unit));
                // (With no snapshot newer there is nothing further on to draw: the view waits a
                // little past the newest it has, and that is then the least.)
                let least = (server - ideal_view).min(f64::from(snapshot) + WAITS * hz);
                m.view.seen.push((now, (least - view) * unit));
                m.clock.seen.push((now, (c.clock().server_now(now) - server) * unit));
                if now >= REST {
                    m.corrections.push(f64::from(c.health().correction));
                    // The stick is never let go of (`wander`), so a figure that stands is one
                    // the page held still, unless a wall did.
                    let (at, is) = (c.clock().own_tick(now), c.me(now).expect("told where they are"));
                    if let Some((was_at, x, y)) = last_own {
                        let moved = f64::from((is.x - x).hypot(is.y - y)) / WALK;
                        let free = [x, y, is.x, is.y].iter().all(|v| v.abs() < HALF - 1.0);
                        m.own.still += u32::from(free && moved < 0.1);
                        m.own.moved = m.own.moved.max(moved);
                        m.own.back = m.own.back.max((was_at - at) * unit);
                    }
                    last_own = Some((at, is.x, is.y));
                    m.view_ahead.0 += u32::from(view > f64::from(snapshot));
                    m.view_ahead.1 += 1;
                    if let Some(was) = last_view.filter(|was| view < *was) {
                        m.view_back = (m.view_back.0 + 1, f64::max(m.view_back.1, (was - view) * unit));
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
    // (Ticks stood in for, as the time they took.)
    m.stood_rest = (m.stood_rest as f64 * unit).ceil() as usize;
    m.stood_after = (m.stood_after as f64 * unit).ceil() as usize;
    m.early = sorted(std::mem::take(&mut m.early));
    m.corrections = sorted(std::mem::take(&mut m.corrections));
    m.unheard = picks - m.events.len() as u32;
    m.events = sorted(std::mem::take(&mut m.events));
    m.missed = p.client.health().events_missed;
    (m.down, m.up) = (p.down.bytes as f64 / END, p.up.bytes as f64 / END);
    m.biggest = p.down.biggest.max(p.up.biggest);
    m.stats = *rig.room.stats();
    m.seated = rig.room.who(p.seat) == Some(Who::Person) && rig.room.game().here[p.seat];
    assert_eq!(rig.room.game().picks, picks, "each act of the witness's once");
    m
}

/// What the kit does on a line today, each at its worst over sixty seeds with a little to spare
/// (eight are played here): a change that makes any of them worse fails here. (Ticks, but where it says otherwise.)
#[derive(Clone, Copy)]
struct Bounds {
    /// Ticks stood in for at rest, from the fault on, and how long after it the last (s).
    stood: (usize, usize, f64),
    /// The lead at rest over the least that would do; the furthest from that; back within (s).
    lead: (f64, f64, f64),
    view: (f64, f64, f64),
    /// The share of frames the view may be ahead of the newest snapshot taken (%). (It steps
    /// back on no line.)
    ahead: f64,
    /// Half of events within, and the worst (ms).
    events: (f64, f64),
    /// The worst correction.
    correction: f64,
    /// The player's own figure: each no worse than this.
    own: Own,
}

struct Line {
    name: &'static str,
    shape: Shape,
    fault: Fault,
    meets: Bounds,
}

const LINES: [Line; 10] = [
    Line {
        name: "good wire",
        shape: GOOD,
        fault: Fault::None,
        meets: Bounds {
            stood: (0, 0, 0.0),
            lead: (1.5, 1.0, 0.0),
            view: (0.3, 0.5, 0.0),
            ahead: 0.0,
            events: (100.0, 100.0),
            correction: 0.0,
            own: Own { still: 0, moved: 1.1, back: 0.0 },
        },
    },
    Line {
        name: "home wifi, fades",
        shape: WIFI,
        fault: Fault::None,
        meets: Bounds {
            stood: (8, 20, f64::MAX),
            lead: (3.5, 5.5, f64::MAX),
            view: (0.3, 0.5, 0.0),
            ahead: 4.0,
            events: (100.0, 300.0),
            correction: 1.0,
            own: Own { still: 0, moved: 2.0, back: 0.0 },
        },
    },
    Line {
        name: "mobile, 2 s tunnel",
        shape: MOBILE,
        fault: Fault::Tunnel(2.0),
        meets: Bounds {
            stood: (3, 66, 0.5),
            // (Its lead moves with the line at any time, as Wi-Fi's does: never far.)
            lead: (2.5, 3.0, f64::MAX),
            view: (0.3, 1.0, 0.0),
            ahead: 8.0,
            events: (160.0, 2_250.0),
            correction: 6.0,
            own: Own { still: 0, moved: 9.0, back: 0.0 },
        },
    },
    Line {
        name: "far, 300 ms",
        shape: FAR,
        fault: Fault::None,
        meets: Bounds {
            stood: (2, 2, f64::MAX),
            lead: (2.5, 2.5, f64::MAX),
            view: (0.3, 0.5, 0.0),
            ahead: 2.0,
            events: (250.0, 300.0),
            correction: 0.0,
            own: Own { still: 0, moved: 2.0, back: 0.0 },
        },
    },
    Line {
        name: "page frozen 1 s",
        shape: STEADY,
        fault: Fault::Freeze(1.0),
        meets: Bounds {
            stood: (0, 35, 0.3),
            lead: (1.5, 2.0, 0.5),
            view: (0.3, 0.5, 0.0),
            ahead: 1.0,
            events: (150.0, 1_100.0),
            correction: 0.0,
            // (What its first frame back moves is what the server had them walk meanwhile.)
            own: Own { still: 0, moved: 11.5, back: 0.0 },
        },
    },
    Line {
        name: "page frozen 5 s",
        shape: STEADY,
        fault: Fault::Freeze(5.0),
        meets: Bounds {
            stood: (0, 160, 0.3),
            lead: (1.5, 2.0, 0.5),
            view: (0.3, 0.5, 0.0),
            ahead: 1.0,
            events: (150.0, 5_100.0),
            correction: 0.0,
            own: Own { still: 0, moved: 11.5, back: 0.0 },
        },
    },
    Line {
        name: "page hidden 5 s",
        shape: STEADY,
        fault: Fault::Hide(5.0),
        meets: Bounds {
            stood: (0, 160, 0.3),
            lead: (1.5, 2.0, 0.5),
            view: (0.3, 0.5, 0.0),
            ahead: 0.0,
            events: (150.0, 5_100.0),
            correction: 0.0,
            own: Own { still: 0, moved: 11.5, back: 0.0 },
        },
    },
    Line {
        name: "way down stalls 1 s",
        shape: STEADY,
        fault: Fault::Stall(1.0),
        meets: Bounds {
            stood: (0, 0, 0.0),
            lead: (1.5, 2.0, 0.5),
            view: (0.3, 0.5, 0.0),
            ahead: 4.0,
            events: (150.0, 1_100.0),
            correction: 0.0,
            own: Own { still: 0, moved: 2.0, back: 0.0 },
        },
    },
    Line {
        name: "page slows to 10 fps",
        shape: STEADY,
        fault: Fault::Slow(10.0),
        // (These two at their worst over eight seeds. Its frames are a tenth of a second: so
        // is what it moves in one, how far the lead goes to cover one, and how much later it
        // hears. Stood in for while the lead gets there, and not after.)
        meets: Bounds {
            stood: (0, 6, 0.6),
            lead: (1.5, 6.0, f64::MAX),
            view: (0.3, 5.0, f64::MAX),
            ahead: 0.0,
            events: (350.0, 350.0),
            correction: 0.0,
            own: Own { still: 0, moved: 9.0, back: 0.0 },
        },
    },
    Line {
        name: "stumbles 0.1 s, 2/s",
        shape: STEADY,
        fault: Fault::Stumbles(0.1, 0.5),
        // (The first stumble is let go as a stop is; from the second the lead goes to cover
        // them, and nothing is stood in for after.)
        meets: Bounds {
            stood: (0, 7, 2.5),
            lead: (1.5, 4.5, f64::MAX),
            view: (0.3, 1.5, 0.0),
            ahead: 0.0,
            events: (190.0, 260.0),
            correction: 0.3,
            own: Own { still: 0, moved: 8.0, back: 0.0 },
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
        self.holds_within(b, seed, NEAR, 0.99);
    }

    /// The same, the lead counted back when it is within `near` of where it rested, and this
    /// share of snapshots changing nothing.
    fn holds_within(&self, b: &Bounds, seed: u64, near: f64, right: f64) {
        let n = format!("{}, {} a second, seed {seed}", self.name, self.hz);
        // Nobody is removed, refused or kept from anything for their line or their page.
        assert!(self.seated, "{n}: still seated");
        assert_eq!(self.unheard + self.missed, 0, "{n}: every event heard");
        // Nor sent a tick less: a line that is far, fades or goes for a while, and a page that
        // stops, are not a line with more on it than it carries.
        assert_eq!(self.stats.ticks_held, 0, "{n}: sent every tick");
        let (down, up) = (self.down * 30.0 / self.hz, self.up * 30.0 / self.hz);
        assert!(down < 1_300.0 && up < 600.0 && self.biggest < 200, "{n}: {down} B/s down at 30 a second");
        assert_eq!(at(&self.corrections, right), 0.0, "{n}: {right} of snapshots change nothing");
        assert!(at(&self.corrections, 1.0) <= b.correction, "{n}: corrected {}", at(&self.corrections, 1.0));
        assert!(self.own.within(&b.own), "{n}: their own figure {:?}", self.own);
        let stood = (self.stood_rest, self.stood_after, self.stood_until);
        assert!(
            stood.0 <= b.stood.0 && stood.1 <= b.stood.1 && stood.2 <= b.stood.2,
            "{n}: stood in {stood:?}"
        );
        for (what, c, b) in [("lead", &self.lead, b.lead), ("view", &self.view, b.view)] {
            let (rest, furthest, back) = (c.rest(), c.furthest(FAULT), c.back_within(self.over(), near));
            assert!((-0.3..=b.0).contains(&rest), "{n}: the {what} rests {rest} over the least");
            assert!(furthest.abs() <= b.1, "{n}: the {what} went {furthest} from its rest");
            assert!(back <= b.2, "{n}: the {what} took {back} s to come back");
        }
        assert_eq!(self.view_back.0, 0, "{n}: the view stepped back {} ticks", self.view_back.1);
        let ahead = 100.0 * f64::from(self.view_ahead.0) / f64::from(self.view_ahead.1);
        assert!(ahead <= b.ahead, "{n}: the view ahead of the newest snapshot in {ahead}% of frames");
        let (half, worst) = (at(&self.events, 0.5), at(&self.events, 1.0));
        assert!(half <= b.events.0 && worst <= b.events.1, "{n}: events {half} ms, at worst {worst}");
    }
}

fn table(rows: &[Measured]) {
    println!(
        "{:<20}| corrected   | own figure        | stood in          early | lead over least      | view over least      stepped     ahead | clock | events, ms       | bytes/s",
        ""
    );
    println!(
        "{:<20}| p99   worst | still moved  back | rest after till,s 5%,ms | rest furthest back,s | rest furthest back,s back        of had|  off  | half worst  lost | down   up",
        "line"
    );
    for m in rows {
        let secs = |s: f64| if m.fault == Fault::None { "    -".into() } else { format!("{s:5.1}") };
        println!(
            "{:<20}| {:4.2} {:6.2} | {:5} {:5.1} {:5.1} | {:4} {:5} {} {:7.1} | {:4.1} {:8.1} {} | {:4.1} {:8.1} {} {:2} x {:4.1} {:5.1}% | {:5.1} | {:4.0} {:5.0} {:5} | {:4.0} {:4.0}",
            m.name,
            at(&m.corrections, 0.99),
            at(&m.corrections, 1.0),
            m.own.still,
            m.own.moved,
            m.own.back,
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
    let (mut shown, mut runs) = (vec![], vec![]);
    for seed in 1..=8 {
        for l in &LINES {
            let m = measure(l.name, l.shape, l.fault, seed);
            runs.push((l.name, m.lead.seen.iter().map(|s| s.1).sum::<f64>().to_bits(), m.stats.bytes));
            m.holds(&l.meets, seed);
            // Nothing moves a count of a fault on any line.
            assert_eq!(m.faults(), [0; 7], "{}, seed {seed}: {:?}", l.name, m.stats);
            if seed == 1 {
                shown.push(m);
            }
        }
    }
    // Eight seeds are eight runs of every line, those with no dice of their own too.
    runs.sort_unstable();
    runs.dedup();
    assert_eq!(runs.len(), 8 * LINES.len(), "a seed is a run of its own on every line");
    println!(
        "ticks, but where it says: 50 s on each line, the fault at 20 s and a part of a tick, seed 1 of 8"
    );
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
        let mut fault_at = 10.0;
        while rig.now < 40.0 {
            if rig.now >= fault_at {
                fault_at = l.fault.strike(&mut rig.pages[me], rig.now);
            }
            if rig.step() == Did::Frame(other) && rig.now > 5.0 {
                corrected = corrected.max(rig.pages[other].client.health().correction);
            }
        }
        let p = &rig.pages[other];
        assert_eq!((p.stood_in(), corrected), (0, 0.0), "{}: the other player", l.name);
        assert_eq!(rig.room.who(rig.pages[me].seat), Some(Who::Person), "{}: still seated", l.name);
        assert_eq!(rig.room.people(), 2);
    }
}

// What the kit once did wrong, each held here to what is right. (Before: a page frozen a second
// came back aimed 21.5 ticks too far ahead and 11.9 further behind, one hidden five seconds 42.0
// ahead; a burst after a way down stalled a second took the view back 11.4 ticks in a frame; five
// seconds frozen passed for a round trip, the server's time read 56.8 ticks ahead and six packets
// were refused as too far ahead; and the player's own figure stood in 38 frames of 40 s on home
// Wi-Fi, in 94 to 466 after each of these.)

/// A page that stopped for a while was not on a slower line: when it is back it should be aimed
/// where it was, not most of a second into the server's future.
#[test]
fn a_page_that_stopped_is_aimed_where_it_was_a_second_after_it_is_back() {
    for fault in [
        Fault::Freeze(0.1),
        Fault::Freeze(0.2),
        Fault::Freeze(0.3),
        Fault::Freeze(0.5),
        Fault::Freeze(1.0),
        Fault::Hide(1.0),
        Fault::Hide(5.0),
        Fault::Hide(20.0),
    ] {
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

/// Whoever pushes on a line that only fades now and then sees themselves walk: every frame, and a
/// frame's walk or little more (being put right after a fade is eased over many).
#[test]
fn a_player_on_wifi_sees_themselves_walk_every_frame() {
    for seed in [1, 2, 3, 34] {
        let m = measure("wifi", WIFI, Fault::None, seed);
        println!("seed {seed}: {:?}", m.own);
        assert_eq!(m.own.still, 0, "seed {seed}: stood still in {} frames", m.own.still);
        assert!(m.own.moved <= 4.0, "seed {seed}: {} frames' walk in one", m.own.moved);
        assert_eq!(m.own.back, 0.0, "seed {seed}");
    }
}

/// A way down that holds everything for a second takes nothing of the player's own from them:
/// their inputs went up as ever, so they are drawn walking as ever. And a page that stopped is,
/// once it runs again, drawn walking from its first frame, at a time that never goes back. (What
/// its first frame back moves is the time it was away, and is not held to anything.)
#[test]
fn a_player_sees_themselves_walk_after_a_fault_as_before_it() {
    for fault in [Fault::Stall(1.0), Fault::Freeze(1.0), Fault::Freeze(5.0), Fault::Hide(5.0)] {
        let m = measure("faulted", STEADY, fault, 1);
        println!("{fault:?}: {:?}", m.own);
        assert_eq!(m.own.still, 0, "{fault:?}: stood still in {} frames", m.own.still);
        assert_eq!(m.own.back, 0.0, "{fault:?}: drawn {} ticks earlier than the frame before", m.own.back);
        if matches!(fault, Fault::Stall(_)) {
            assert!(m.own.moved <= 2.0, "{fault:?}: {} frames' walk in one", m.own.moved);
        }
    }
}

/// A tick is the game's own business: the line and the page are what they are in seconds. The
/// same lines with the game at 20 and at 60 ticks a second are held to what they are at 30, in
/// time. What differs is what is counted in ticks and says so: two ticks of input in hand and a
/// stand-in of four are less time at 60 and more at 20, and a line that loses by the datagram
/// loses that many more.
#[test]
fn a_line_is_the_same_line_whatever_the_games_tick_rate() {
    type Play = fn(&'static str, Shape, Fault, u64) -> Measured;
    let started = std::time::Instant::now();
    for (hz, play) in [(20.0, measure_at::<20> as Play), (60.0, measure_at::<60> as Play)] {
        // A tick at this rate in ticks at 30, where that is more than one; and the other way.
        let (grain, more) = (f64::max(1.0, 30.0 / hz), f64::max(1.0, hz / 30.0));
        let mut shown = vec![];
        for seed in 1..=8 {
            for l in &LINES {
                let m = play(l.name, l.shape, l.fault, seed);
                let (mut b, loses) = (l.meets, l.shape.loss > 0.0 || l.shape.fade > 0.0);
                // The lead goes up a tick at a time, and rests within one.
                b.lead = (b.lead.0 * grain, b.lead.1 * grain, if loses { f64::MAX } else { b.lead.2 });
                // The view rests two ticks behind the newest snapshot, and an event is heard
                // as it gets to its tick: three ticks of this rate for three at 30.
                let later = 3.0 * (1000.0 / hz - 1000.0 / 30.0).max(0.0);
                b.events = (b.events.0 + later, b.events.1 + later);
                b.view.0 += 0.1;
                // A line that loses by the datagram has that many more lost, and two ticks in
                // hand are less time to lose them in.
                let mut right = 0.99;
                if loses {
                    b.stood =
                        ((b.stood.0 as f64 * more) as usize, (b.stood.1 as f64 * more) as usize, f64::MAX);
                    b.ahead *= more;
                    right = 1.0 - 0.01 * more;
                }
                // What a page back from a stop moves at once is what the server's stand-in
                // walked: four ticks, whatever a tick is.
                if matches!(l.fault, Fault::Freeze(_) | Fault::Hide(_)) {
                    b.own.moved *= grain;
                }
                m.holds_within(&b, seed, NEAR * grain, right);
                assert_eq!(m.faults(), [0; 7], "{}, {hz} a second, seed {seed}: {:?}", l.name, m.stats);
                // And what is time alone is the same to the tick of 30: the server's time as the
                // page has it, and where the view is after a fault.
                let (clock, view) = (m.clock.furthest(FAULT), m.view.furthest(FAULT));
                assert!(clock.abs() <= 1.0, "{}, {hz} a second: the server's time {clock} off", l.name);
                assert!(view.abs() <= b.view.1, "{}, {hz} a second: the view {view} from its rest", l.name);
                if seed == 1 {
                    shown.push(m);
                }
            }
        }
        println!("the game at {hz} ticks a second, in thirtieths of a second where the table says ticks:");
        table(&shown);
    }
    println!("two rates took {:.2} s", started.elapsed().as_secs_f64());
}
