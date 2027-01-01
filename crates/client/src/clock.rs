//! What time it is on the server, how far ahead to run the player's input, and how far behind to
//! draw everyone else. Times here are in ticks; `now` is the page's clock in seconds. Everything
//! that is a property of a line or of a page is a constant in seconds, so a game at any tick rate
//! is steered alike; what is a count of ticks (two in hand, two to draw between) stays one.
//!
//! - [`Clock::server_now`]: the snapshot of tick `T` left as `T` was stepped, so when it lands the
//!   server is half a round trip past `T`. What is kept is when snapshots land: one may be held up
//!   on its way or wait for its page to read it, never the other way, so the early ones say what
//!   time it is and a late one says little. Those read together say nothing a page could not
//!   have made up by stopping, whatever their number: only time itself moves the estimate back.
//! - [`Clock::input_tick`]: input for a tick must be there before the tick is stepped, so the
//!   player runs ahead. The server says with every snapshot how many ticks of input it has in hand,
//!   and the lead is steered to keep about two. It is the least of the last second that matters: a
//!   page that sends in bursts has plenty just after one and none just before the next. A report
//!   of none in hand is weighed when the page next makes a frame, the least since its last: a
//!   page that is slow, or stops for a moment again and again, is given the lead its pace takes,
//!   and one that made no frames (out of view, or stopped for long) is given none for that. Nor
//!   is any given when the server had heard nothing for so long that no lead would have had the
//!   input there.
//! - [`Clock::view_tick`]: everyone else is drawn a little in the past, between two snapshots that
//!   have both come; more so when they come unevenly.
//!
//! What is drawn, and the tick input is made for, follow these at a bounded pace: a few percent
//! off real time while near, half as fast or half again at most when far. None of them ever goes
//! back. Only forward may one jump, when it is left so far behind that there was an outage.

/// Ticks of input the server should have in hand: a packet lost then costs nothing.
const TARGET_DEPTH: f64 = 2.0;
/// The least depth is taken over this long (s), kept in this many parts.
const WINDOW: f64 = 1.0;
const PARTS: usize = 8;
/// Lead put on a second for each tick the server is short of that; in one frame, that tick at
/// most.
const RAISE: f64 = 9.0;
/// How long the server must have had input to spare before the lead gives any back (s).
const CONFIRM: f64 = 1.0;
/// Lead given back a second for each tick to spare, and the most, as a share of real time.
const SHED: f64 = 0.6;
const SHED_MOST: f64 = 0.1;
/// The most the lead is over the way up (s, and ticks: the server keeps 62 ahead).
const LEAD_MOST: f64 = 0.5;
const LEAD_MOST_TICKS: f64 = 48.0;
/// The server's newest packet was older than this when it answered (s): the player's input was
/// not late, it was not coming, and the most lead there is would not have had it there.
const FRESH: f64 = LEAD_MOST;
/// A page that made no frame for longer than this had stopped (s): what the server ran short of
/// meanwhile is nothing more lead would have had there.
pub const AWAY: f64 = LEAD_MOST;
/// A page that stumbles again within this long of the last time (s) is one that stumbles: once
/// is let go. (A lead put on is given back within about as long, so one rarer is not held.)
const AGAIN: f64 = 5.0;

/// The most time between two snapshots that counts as time passed (s): longer is a gap, and says
/// no more than this much.
const STEP: f64 = 0.1;
/// A snapshot this far from the estimate (s): the first, or the server's clock moved.
const FAR: f64 = 0.2;
/// Snapshots come far late for this long (s) before they are believed. A page that stalled reads
/// a whole burst late in one instant, which is no time at all.
const LATE_FOR: f64 = 0.25;
/// How the estimate follows a snapshot that came early (1/s), and one that came late (1/s, and at
/// most this share of real time): a late one may only have been held up.
const EARLY: f64 = 3.0;
const LATE: f64 = 0.6;
const LATE_MOST: f64 = 0.05;
/// The most the round trip rises, as a share of real time: a sample can only be too long.
const RTT_RISE: f64 = 0.1;
/// How the unevenness of snapshots is smoothed (1/s).
const UNEVEN: f64 = 1.5;
/// The most everyone else is drawn behind the newest snapshot for its unevenness (s), whatever
/// the tick rate: a slow page reads them in bursts, and drawing later draws no more of them. And
/// in ticks, as a page keeps only so many records to draw between.
const BEHIND_MOST: f64 = 0.25;
const BEHIND_MOST_TICKS: f64 = 24.0;
/// How far past the newest snapshot the view runs before it waits (s): there is nothing there to
/// draw, and a view that stood still has less to come back from if the server's time went back.
const HOLD: f64 = 0.2;

/// The input's time is where it was put when it is this near (s): only then is the lead steered.
const SETTLED: f64 = 0.1;

/// How the drawn clocks close on their estimates (1/s), and the most, as a share of real time.
const EASE: f64 = 2.5;
const SLEW: f64 = 0.5;
/// A drawn clock this far behind (s) jumps forward: time it could not have kept up with.
const SNAP: f64 = 0.2;

/// An offset that closes on its target at a bounded pace, worked out when it is read: however
/// snapshots bunch up, no frame moves it faster.
#[derive(Clone, Copy, Debug, Default)]
struct Ease {
    to: f64,
    gap: f64,
    since: f64,
}

impl Ease {
    /// Where it is at `now`, moving `most` ticks a second at most.
    fn at(&self, now: f64, most: f64) -> f64 {
        let t = (now - self.since).max(0.0);
        // Within `knee` the pace falls with the gap; past it, it is the most there is.
        let knee = most / EASE;
        let far = self.gap.abs() - knee;
        let gap = if far <= 0.0 {
            self.gap * (-EASE * t).exp()
        } else if t * most < far {
            self.gap - self.gap.signum() * most * t
        } else {
            self.gap.signum() * knee * (-EASE * (t - far / most)).exp()
        };
        self.to + gap
    }

    fn aim(&mut self, now: f64, here: f64, to: f64) {
        *self = Ease { to, gap: here - to, since: now };
    }
}

/// What a snapshot says of the player's input.
#[derive(Clone, Copy, Debug)]
pub struct Said {
    /// Ticks of the player's input the server had in hand.
    pub depth: u8,
    /// How old the newest packet it had from the player was (s).
    pub held: f64,
}

#[derive(Clone, Debug)]
pub struct Clock {
    hz: f64,
    /// The tick whose snapshot is landing now, less `now` in ticks.
    arrive: Option<f64>,
    /// The round trip (s): near the least of late, as waiting only adds to a sample.
    pub rtt: f64,
    timed: bool,
    /// How unevenly snapshots come, smoothed (ticks).
    pub jitter: f64,
    /// How far ahead of the server the player's input runs, and how far behind it everyone else is
    /// drawn (ticks).
    pub lead: f64,
    pub behind: f64,
    /// When a snapshot was last taken, and one that came early; the newest tick of any.
    stamp: f64,
    early: f64,
    newest: u32,
    /// Since when every snapshot has come far late.
    late_since: Option<f64>,
    /// The least depth reported in each part of the window, by the part's number; and since when
    /// they have been kept.
    depths: [(i64, u8); PARTS],
    since: f64,
    /// Reports of ticks before this one say nothing of the line: the page had stopped.
    steer_from: u32,
    /// The most the server was short by, of what it said since the page's last frame, if it said
    /// anything; and when a frame last had something to weigh.
    short: Option<f64>,
    weighed: f64,
    /// When the page last made a frame late for its pace.
    stumble: f64,
    own: Ease,
    draw: Ease,
    view: Ease,
}

impl Clock {
    pub fn new(hz: u32) -> Self {
        let hz = f64::from(hz);
        let half = 0.05 * hz;
        Self {
            hz,
            arrive: None,
            rtt: 0.1,
            timed: false,
            jitter: 0.5,
            lead: half + TARGET_DEPTH + 0.5,
            behind: half + 2.5,
            stamp: f64::NEG_INFINITY,
            early: f64::NEG_INFINITY,
            newest: 0,
            late_since: None,
            depths: [(i64::MIN, 0); PARTS],
            since: f64::NEG_INFINITY,
            steer_from: 0,
            short: None,
            weighed: f64::NEG_INFINITY,
            stumble: f64::NEG_INFINITY,
            own: Ease::default(),
            draw: Ease::default(),
            view: Ease::default(),
        }
    }

    pub fn synced(&self) -> bool {
        self.arrive.is_some()
    }

    pub fn server_now(&self, now: f64) -> f64 {
        now * self.hz + self.arrive.unwrap_or(0.0) + self.rtt * 0.5 * self.hz
    }

    /// The most a drawn clock gains or loses on real time (ticks a second).
    fn most(&self) -> f64 {
        SLEW * self.hz
    }

    /// The time the player's input is made for. It never goes back, and jumps only forward.
    fn input_time(&self, now: f64) -> f64 {
        now * self.hz + self.own.at(now, self.most())
    }

    /// The tick the player's next input is for.
    pub fn input_tick(&self, now: f64) -> u32 {
        self.input_time(now).floor().max(0.0) as u32
    }

    /// The time the player's own state is drawn at: a tick behind their input, so there are always
    /// two to draw between. It follows the input's time from behind, and never goes back.
    pub fn own_tick(&self, now: f64) -> f64 {
        now * self.hz + self.draw.at(now, self.most()) - 1.0
    }

    /// The time everyone else is drawn at. It never goes back; with nothing newer to draw it waits
    /// a little past the newest snapshot there is.
    pub fn view_tick(&self, now: f64) -> f64 {
        (now * self.hz + self.view.at(now, self.most())).min(f64::from(self.newest) + HOLD * self.hz)
    }

    /// How long since a snapshot was taken (s).
    pub fn silent(&self, now: f64) -> f64 {
        (now - self.stamp).max(0.0)
    }

    /// The page made no input for a while and carries on from `tick`: what the server says of
    /// the ticks before it is the page's doing, not the line's.
    pub fn resumed(&mut self, tick: u32, now: f64) {
        self.steer_from = self.steer_from.max(tick);
        self.forget(now);
    }

    fn forget(&mut self, now: f64) {
        self.depths = [(i64::MIN, 0); PARTS];
        self.since = now;
        (self.short, self.weighed) = (None, now);
    }

    /// The page makes a frame at `now` far later than its frames come, and carries on from
    /// `tick`. Once is a stop, and what the server says of the ticks before it is the page's
    /// doing as for any; a page that does it again and again is weighed as one that is slow, and
    /// given the lead that covers it.
    pub fn stumbled(&mut self, tick: u32, now: f64) {
        if now - std::mem::replace(&mut self.stumble, now) <= AGAIN {
            self.framed(now);
        } else {
            self.resumed(tick, now);
        }
    }

    /// The page makes a frame at `now`, as it has been doing: if the server ran short of the
    /// player's input since the last, the lead goes up, by what it was short at most. The
    /// input's time goes up with it at once (it is wanted now), and what is drawn follows.
    pub fn framed(&mut self, now: f64) {
        let Some(short) = self.short.take() else { return };
        let since = std::mem::replace(&mut self.weighed, now);
        let most = self.rtt * 0.5 * self.hz + (LEAD_MOST * self.hz).min(LEAD_MOST_TICKS);
        let raise = (short * (RAISE * (now - since)).clamp(0.0, 1.0)).min(most - self.lead);
        if raise <= 0.0 {
            return;
        }
        let pace = self.most();
        let (own, draw, to) = (self.own.at(now, pace), self.draw.at(now, pace), self.own.to + raise);
        self.lead += raise;
        self.own.aim(now, own + raise, to);
        self.draw.aim(now, draw, to);
        self.depths = [(i64::MIN, 0); PARTS];
        self.since = now;
    }

    /// Takes a snapshot of `tick` that came at `now`, with a round trip it timed and what it said
    /// of the player's input.
    pub fn on_snapshot(&mut self, tick: u32, now: f64, rtt: Option<f64>, said: Said) {
        let hz = self.hz;
        let first = self.arrive.is_none();
        // Time passed since the last: none, for one read in the same instant.
        let dt = (now - self.stamp).clamp(0.0, STEP);
        if let Some(r) = rtt.filter(|r| (0.0..5.0).contains(r)) {
            self.rtt =
                if !self.timed || r < self.rtt { r } else { self.rtt + (r - self.rtt).min(RTT_RISE * dt) };
            self.timed = true;
        }
        let half = self.rtt * 0.5 * hz;

        let sample = f64::from(tick) - now * hz;
        let was = self.arrive.unwrap_or(sample);
        let off = sample - was;
        let far_late = off < -FAR * hz;
        let arrive = if off > FAR * hz {
            sample
        } else if off > 0.0 {
            // Early is as good as its word, and so counts for all the time since the last early
            // one, however many late ones a slow page read before it.
            let since = (now - self.early).clamp(0.0, STEP);
            self.early = now;
            was + off * (1.0 - (-EARLY * since).exp())
        } else if far_late && self.late_since.is_some_and(|since| now - since >= LATE_FOR) {
            // Far late for as long as this, snapshot after snapshot: the server's time went back
            // (its tick came late and it carried on from there), or the way down got much longer.
            sample
        } else {
            was + (LATE * dt * off).max(-LATE_MOST * hz * dt)
        };
        self.late_since = if far_late { self.late_since.or(Some(now)) } else { None };
        self.arrive = Some(arrive);
        if !far_late {
            let uneven = (sample - arrive).abs();
            self.jitter += (1.0 - (-UNEVEN * dt).exp()) * (uneven - self.jitter);
        }

        // Where the drawn clocks are before anything moves them.
        let most = self.most();
        let (own, draw, free) = (self.own.at(now, most), self.draw.at(now, most), self.view.at(now, most));
        self.steer(tick, now, dt, said, first || (own - self.own.to).abs() < SETTLED * hz);
        self.lead = self.lead.clamp(half + 0.5, half + (LEAD_MOST * hz).min(LEAD_MOST_TICKS));
        // The newest snapshot in hand is half a round trip old; stay two ticks behind that, so one
        // lost leaves two to draw between, and more when they come unevenly.
        let margin = (1.5 + 2.0 * self.jitter).clamp(2.0, (BEHIND_MOST * hz).clamp(2.0, BEHIND_MOST_TICKS));
        self.behind = half + margin;

        // Both go where they are put at the bounded pace, so neither ever goes back.
        let to = arrive + half + self.lead;
        let jump = first || to - own > SNAP * hz;
        if jump {
            // Input is made from somewhere else at once: what is said of the ticks before
            // there was never the lead's to answer for.
            self.resumed((now * hz + to).floor().max(0.0) as u32, now);
        }
        self.own.aim(now, if jump { to } else { own }, to);
        self.draw.aim(now, if jump { to } else { draw }, to);
        // A view that waited for want of snapshots is where it waited, if it must now be further
        // back than that; else it is where it would have been, and jumps there when they come.
        let to = arrive - margin;
        let shown = free.min(f64::from(self.newest) + HOLD * hz - now * hz);
        let here = if first || to - free > SNAP * hz {
            to
        } else if to < shown {
            shown
        } else {
            free
        };
        self.view.aim(now, here, to);
        self.newest = self.newest.max(tick);
        self.stamp = self.stamp.max(now);
    }

    /// Takes what the server had in hand: short, it is kept for the page's next frame to weigh;
    /// to spare for a while, the lead gives some back.
    fn steer(&mut self, tick: u32, now: f64, dt: f64, said: Said, settled: bool) {
        // While the input's time is on its way to where it was put (the server's time moved),
        // what the server has in hand says nothing of the lead, and nor does what it had before.
        // Nor does what is said of ticks from before the page last stopped.
        if !settled {
            self.forget(now);
            return;
        }
        if tick < self.steer_from {
            return;
        }
        let depth = f64::from(said.depth);
        let short = self.short.get_or_insert(0.0);
        if depth < TARGET_DEPTH {
            if said.held <= FRESH {
                *short = short.max(TARGET_DEPTH - depth);
            }
            return;
        }
        let part = (now * PARTS as f64 / WINDOW).floor() as i64;
        let slot = &mut self.depths[part.rem_euclid(PARTS as i64) as usize];
        *slot = if slot.0 == part { (part, slot.1.min(said.depth)) } else { (part, said.depth) };
        let least =
            self.depths.iter().filter(|d| d.0 > part - PARTS as i64).map(|d| d.1).min().unwrap_or(said.depth);
        // To spare for a while: less, at a pace a player does not see.
        if now - self.since >= CONFIRM && f64::from(least) > TARGET_DEPTH {
            self.lead -= (SHED * (f64::from(least) - TARGET_DEPTH)).min(SHED_MOST * self.hz) * dt;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server 1,000 ticks old on a steady line of `rtt` seconds, heard for `secs` from `from`:
    /// the depth follows the lead. The time it is then.
    fn settle(c: &mut Clock, hz: f64, rtt: f64, from: f64, secs: f64) -> f64 {
        let mut now = from;
        while now < from + secs {
            let tick = (1000.0 + (now - rtt / 2.0) * hz) as u32;
            let depth = (c.lead - rtt / 2.0 * hz - 0.5).max(0.0) as u8;
            c.on_snapshot(tick, now, Some(rtt), Said { depth, held: 0.0 });
            c.framed(now);
            now += 1.0 / hz;
        }
        now
    }

    #[test]
    fn it_finds_the_server_and_runs_ahead_of_it_by_what_the_server_needs() {
        for hz in [20.0, 30.0, 60.0, 128.0] {
            let mut c = Clock::new(hz as u32);
            let now = settle(&mut c, hz, 0.1, 5.0, 20.0);
            let truth = 1000.0 + now * hz;
            assert!((c.server_now(now) - truth).abs() < 1.0, "{hz}: {}", c.server_now(now) - truth);
            // The way up and two or three in hand, whatever a tick is.
            let spare = c.lead - 0.05 * hz;
            assert!((2.0..4.0).contains(&spare), "{hz}: lead {}", c.lead);
            assert!((c.own_tick(now) - (c.server_now(now) + c.lead - 1.0)).abs() < 0.3);
            let behind = truth - c.view_tick(now) - 0.05 * hz;
            assert!((2.0..3.5).contains(&behind), "{hz}: behind {behind}");
        }
    }

    /// The page stops for `froze` seconds and reads what came meanwhile at once, stamped then:
    /// round trips that long, depths that ran out, every one late. Nothing moves.
    #[test]
    fn a_burst_read_late_moves_nothing_however_long() {
        for (hz, froze) in [(30.0, 0.5), (30.0, 1.0), (30.0, 2.0), (30.0, 4.5), (60.0, 1.0), (20.0, 2.0)] {
            let mut c = Clock::new(hz as u32);
            let went = settle(&mut c, hz, 0.1, 5.0, 10.0);
            let back = went + froze;
            // (Where the view would be had snapshots come: while none did, it waited.)
            let view = c.server_now(back) - c.behind;
            let before = (c.server_now(back), view, c.input_tick(back), c.lead, c.rtt);
            let made = c.input_tick(went);
            for k in 0..(froze * hz) as u32 {
                let tick = (1000.0 + (went - 0.05) * hz) as u32 + k;
                let rtt = Some(froze - f64::from(k) / hz + 0.1);
                let said = Said { depth: made.saturating_sub(tick).min(3) as u8, held: f64::from(k) / hz };
                c.on_snapshot(tick, back, rtt, said);
            }
            let after = (c.server_now(back), c.view_tick(back), c.input_tick(back), c.lead, c.rtt);
            assert!(
                (after.0 - before.0).abs() < 0.5,
                "{hz}, {froze} s: the server's time {before:?} {after:?}"
            );
            assert!((after.1 - before.1).abs() < 0.5, "{hz}, {froze} s: the view {before:?} {after:?}");
            assert!(after.2.abs_diff(before.2) <= 1, "{hz}, {froze} s: the input {before:?} {after:?}");
            assert!((after.3 - before.3).abs() < 0.5, "{hz}, {froze} s: the lead {before:?} {after:?}");
            assert!(
                (after.4 - before.4).abs() < 0.02,
                "{hz}, {froze} s: the round trip {before:?} {after:?}"
            );
        }
    }

    /// A page out of view reads every snapshot as it comes and makes no frame: the server has
    /// no input in hand, and says so thirty times a second.
    #[test]
    fn a_page_that_makes_no_frames_is_not_given_more_lead() {
        let mut c = Clock::new(30);
        let went = settle(&mut c, 30.0, 0.1, 5.0, 10.0);
        let (lead, made) = (c.lead, c.input_tick(went));
        let mut now = went;
        for k in 0..300u32 {
            let tick = (1000.0 + (went - 0.05) * 30.0) as u32 + k;
            let depth = made.saturating_sub(tick).min(3) as u8;
            c.on_snapshot(tick, now, None, Said { depth, held: f64::from(k) / 30.0 });
            now += 1.0 / 30.0;
        }
        // Back, it carries on from where it is: nothing said meanwhile is weighed.
        c.resumed(c.input_tick(now), now);
        c.framed(now);
        assert_eq!(c.lead, lead);
        // And an input that is on its way and late is: at once, and no further than its bound.
        for _ in 0..300 {
            let tick = (1000.0 + (now - 0.05) * 30.0) as u32;
            c.on_snapshot(tick, now, None, Said { depth: 0, held: 0.03 });
            c.framed(now);
            now += 1.0 / 30.0;
        }
        assert!(c.lead > lead + 3.0 && c.lead <= 1.5 + 15.0 + 1e-9, "{lead} to {}", c.lead);
    }

    /// A page that makes a frame every `every` seconds reads what came since in one instant, the
    /// last of it saying the server had run dry: that is weighed once a frame, by the least said,
    /// and the lead goes up a frame at a time by no more than the server was short.
    #[test]
    fn a_burst_a_slow_page_reads_raises_the_lead_by_its_least_once() {
        for (hz, every) in [(30.0, 0.2), (30.0, 0.25), (60.0, 0.1), (20.0, 0.25)] {
            let mut c = Clock::new(hz as u32);
            let mut now = settle(&mut c, hz, 0.1, 5.0, 10.0);
            let n = (every * hz) as u32;
            for _ in 0..40 {
                now += every;
                let (lead, newest) = (c.lead, (1000.0 + (now - 0.05) * hz) as u32);
                // The depth falls a tick a snapshot, to what the lead leaves at the frame's end.
                let spare = (c.lead - 0.05 * hz - 0.5 - f64::from(n)).max(0.0) as u32;
                for k in (0..n).rev() {
                    let said = Said { depth: (spare + k).min(9) as u8, held: every * 0.9 };
                    c.on_snapshot(newest - k, now, Some(0.1 + every), said);
                }
                assert_eq!(c.lead, lead, "{hz}, {every}: nothing is raised until the page's frame");
                c.framed(now);
                assert!(c.lead - lead <= TARGET_DEPTH, "{hz}, {every}: {lead} to {} in a frame", c.lead);
            }
            // The way up, two in hand and a frame of its own.
            let needs = 0.05 * hz + TARGET_DEPTH + f64::from(n);
            assert!((needs..needs + 2.0).contains(&c.lead), "{hz}, {every}: {} for {needs}", c.lead);
        }
    }

    /// Whatever it is told, and whenever it is asked, none of its three times goes back, and the
    /// player's own never moves at less than half the pace of time.
    #[test]
    fn no_time_it_gives_goes_back() {
        let mut r = 12345u64;
        let mut dice = move || {
            r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (r >> 40) as f64 / (1u64 << 24) as f64
        };
        for hz in [20.0, 30.0, 60.0] {
            let mut c = Clock::new(hz as u32);
            let mut now = settle(&mut c, hz, 0.1, 5.0, 3.0);
            let (mut server, mut down) = (1000.0 + now * hz, 0.05);
            let mut last = (c.input_tick(now), c.own_tick(now), c.view_tick(now));
            for k in 0..20_000 {
                let dt = dice() * 0.02;
                now += dt;
                server += dt * hz;
                // Now and then: the server's time goes back, the way down changes, a burst.
                match (dice() * 2000.0) as u32 {
                    0 => server -= dice() * 2.0 * hz,
                    1 => down = 0.01 + dice() * 0.4,
                    _ => {}
                }
                if dice() < 0.4 {
                    let tick = (server - (down + dice() * 0.03) * hz).max(0.0) as u32;
                    let said = Said { depth: (dice() * 5.0) as u8, held: dice() * 0.3 };
                    c.on_snapshot(tick, now, Some(2.0 * down + dice() * 0.5), said);
                }
                if dice() < 0.5 {
                    c.framed(now);
                }
                let is = (c.input_tick(now), c.own_tick(now), c.view_tick(now));
                assert!(is.0 >= last.0, "{hz}, {k}: the input's tick went back, {} to {}", last.0, is.0);
                let pace = (is.1 - last.1) / (dt * hz).max(1e-9);
                assert!(
                    dt < 1e-6 || pace > 0.49,
                    "{hz}, {k}: the player's own time at {pace} of time's pace"
                );
                // (The view may wait, for want of anything newer to draw.)
                assert!(is.2 >= last.2 - 1e-6, "{hz}, {k}: the view went back {}", last.2 - is.2);
                last = is;
            }
        }
    }

    /// A server whose tick came late carried on from there: every snapshot is late from then on,
    /// one after another as time passes, and that is believed.
    #[test]
    fn a_server_whose_time_went_back_is_believed_within_a_second() {
        for hz in [20.0, 30.0, 60.0] {
            let mut c = Clock::new(hz as u32);
            let went = settle(&mut c, hz, 0.1, 5.0, 10.0);
            let mut now = went + 1.0;
            while now < went + 2.0 {
                let tick = (1000.0 + (now - 1.0 - 0.05) * hz) as u32;
                c.on_snapshot(tick, now, Some(0.1), Said { depth: 9, held: 0.0 });
                now += 1.0 / hz;
            }
            let truth = 1000.0 + (now - 1.0) * hz;
            assert!((c.server_now(now) - truth).abs() < 1.5, "{hz}: {} off", c.server_now(now) - truth);
            // The newest snapshot there is, is of half a round trip ago.
            assert!(c.view_tick(now) < truth - 0.05 * hz + 1.0, "{hz}: the view is the past again");
        }
    }

    /// What the clock costs a page: a snapshot taken, and a frame weighed with its three times
    /// read. Printed for whoever changes it, in a few milliseconds of run; held only to being
    /// nothing beside a frame, which says little, as a timing on a busy box can say no more.
    #[test]
    fn a_snapshot_and_a_frame_cost_a_page_nothing_it_would_see() {
        let run = |frames: bool| {
            let mut c = Clock::new(30);
            let (mut now, mut sum) = (settle(&mut c, 30.0, 0.1, 5.0, 10.0), 0.0);
            let started = std::time::Instant::now();
            for k in 0..20_000u32 {
                now += 1.0 / 30.0;
                let tick = (1000.0 + (now - 0.05) * 30.0) as u32;
                // Now short, now to spare, now late: every way through it.
                let late = if k % 64 == 0 { 0.1 } else { 0.0 };
                c.on_snapshot(tick, now + late, Some(0.1 + late), Said { depth: (k % 5) as u8, held: 0.0 });
                if frames {
                    c.framed(now);
                    sum += f64::from(c.input_tick(now)) + c.own_tick(now) + c.view_tick(now);
                }
            }
            std::hint::black_box((sum, c.lead));
            started.elapsed().as_secs_f64() * 1e9 / 20_000.0
        };
        // (The least of a few short runs: a box that is doing something else lengthens the rest.)
        let snapshot = (0..8).map(|_| run(false)).fold(f64::MAX, f64::min);
        let both = (0..8).map(|_| run(true)).fold(f64::MAX, f64::min);
        println!(
            "a snapshot taken: {snapshot:.0} ns; and a frame weighed with its three times read: {both:.0} ns"
        );
        assert!(both < 5_000.0, "{snapshot} ns, {both} ns");
    }
}
