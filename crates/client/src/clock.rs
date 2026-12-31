//! What time it is on the server, how far ahead to run the player's input, and how far behind to
//! draw everyone else. Times here are in ticks; `now` is the page's clock in seconds.
//!
//! - [`Clock::server_now`]: the snapshot of tick `T` left as `T` was stepped, so when it lands the
//!   server is half a round trip past `T`.
//! - [`Clock::input_tick`]: input for a tick must be there before the tick is stepped, so the
//!   player runs ahead. The server says with every snapshot how many ticks of input it has in hand,
//!   and the lead is steered to keep about two. It is the least of the last second that matters: a
//!   page that sends in bursts has plenty just after one and none just before the next.
//! - [`Clock::view_tick`]: everyone else is drawn a little in the past, between two snapshots that
//!   have both come; more so when they come unevenly.
//!
//! What is drawn follows these on a spring, a few percent off real time at most, so nothing lurches
//! when the clock is put right.

/// Ticks of input the server should have in hand.
const TARGET_DEPTH: f64 = 2.0;
/// Snapshots the least depth is taken over.
const WINDOW: usize = 30;
/// A snapshot this far from the estimate (ticks): the first, or the server's clock moved.
const FAR: f64 = 6.0;
/// Far-late snapshots in a row before they are believed: a page that stalled stamps a whole burst
/// late at once, and that must not drag the clock back.
const LATE_RUN: u32 = 15;
/// The most one late snapshot moves the estimate back.
const LATE_STEP: f64 = 0.05;
/// How the drawn clocks close on their estimates (1/s).
const EASE: f64 = 2.5;
/// A drawn clock this far off (ticks) jumps.
const EASE_SNAP: f64 = 4.0;

/// An offset that follows its target on a critically damped spring.
#[derive(Clone, Copy, Debug, Default)]
struct Ease {
    to: f64,
    gap: f64,
    pace: f64,
    since: f64,
    set: bool,
}

impl Ease {
    fn state(&self, now: f64) -> (f64, f64) {
        let t = (now - self.since).max(0.0);
        let e = (-EASE * t).exp();
        let j = self.pace + self.gap * EASE;
        ((self.gap + j * t) * e, (self.pace - j * EASE * t) * e)
    }

    fn at(&self, now: f64) -> f64 {
        self.to + self.state(now).0
    }

    fn aim(&mut self, now: f64, to: f64) {
        let (gap, pace) = self.state(now);
        let here = self.to + gap;
        (self.gap, self.pace) =
            if !self.set || (to - here).abs() > EASE_SNAP { (0.0, 0.0) } else { (here - to, pace) };
        (self.to, self.since, self.set) = (to, now, true);
    }
}

#[derive(Clone, Debug)]
pub struct Clock {
    hz: f64,
    offset: Option<f64>,
    /// The round trip, smoothed (s).
    pub rtt: f64,
    /// How unevenly snapshots come, smoothed (ticks).
    pub jitter: f64,
    /// How far ahead of the server the player's input runs, and how far behind it everyone else is
    /// drawn (ticks).
    pub lead: f64,
    pub behind: f64,
    depths: [u8; WINDOW],
    seen: usize,
    late_run: u32,
    own: Ease,
    view: Ease,
}

impl Clock {
    pub fn new(hz: u32) -> Self {
        Self {
            hz: f64::from(hz),
            offset: None,
            rtt: 0.1,
            jitter: 0.5,
            lead: 4.0,
            behind: 4.0,
            depths: [0; WINDOW],
            seen: 0,
            late_run: 0,
            own: Ease::default(),
            view: Ease::default(),
        }
    }

    pub fn synced(&self) -> bool {
        self.offset.is_some()
    }

    pub fn server_now(&self, now: f64) -> f64 {
        now * self.hz + self.offset.unwrap_or(0.0)
    }

    /// The tick the player's next input is for.
    pub fn input_tick(&self, now: f64) -> u32 {
        (self.server_now(now) + self.lead).floor().max(0.0) as u32
    }

    /// The time the player's own state is drawn at: a tick behind their input, so there are always
    /// two to draw between.
    pub fn own_tick(&self, now: f64) -> f64 {
        now * self.hz + self.own.at(now) - 1.0
    }

    /// The time everyone else is drawn at.
    pub fn view_tick(&self, now: f64) -> f64 {
        now * self.hz + self.view.at(now)
    }

    /// Takes a snapshot of `tick` that came at `now`, with a round trip it timed and the server's
    /// input depth.
    pub fn on_snapshot(&mut self, tick: u32, now: f64, rtt: Option<f64>, depth: u8) {
        if let Some(r) = rtt.filter(|r| (0.0..5.0).contains(r)) {
            self.rtt = if self.offset.is_none() { r } else { self.rtt * 0.9 + r * 0.1 };
        }
        let half = self.rtt * 0.5 * self.hz;
        let sample = f64::from(tick) + half - now * self.hz;
        let far_late = self.offset.is_some_and(|o| o - sample > FAR);
        self.late_run = if far_late { self.late_run + 1 } else { 0 };
        let offset = match self.offset {
            None => sample,
            Some(o) if sample - o > FAR => sample,
            Some(_) if self.late_run >= LATE_RUN => {
                self.late_run = 0;
                sample
            }
            // A late snapshot says less than an early one: it may only have been held up.
            Some(o) if sample > o => o + 0.1 * (sample - o),
            Some(o) => o + (0.02 * (sample - o)).max(-LATE_STEP),
        };
        self.offset = Some(offset);
        if !far_late {
            self.jitter += 0.05 * ((sample - offset).abs().min(FAR) - self.jitter);
        }

        self.depths[self.seen % WINDOW] = depth;
        self.seen += 1;
        let least = *self.depths[..self.seen.min(WINDOW)].iter().min().unwrap_or(&depth);
        let (depth, least) = (f64::from(depth), f64::from(least));
        // Running dry: more lead at once. To spare for a whole second: less, slowly.
        if depth < TARGET_DEPTH {
            self.lead += 0.3 * (TARGET_DEPTH - depth);
        } else if least > TARGET_DEPTH {
            self.lead -= 0.02 * (least - TARGET_DEPTH);
        }
        self.lead = self.lead.clamp(half + 0.5, half + 45.0);
        // The newest snapshot in hand is half a round trip old; stay two ticks behind that, so one
        // lost leaves two to draw between, and more when they come unevenly.
        self.behind = half + (1.5 + 2.0 * self.jitter).clamp(2.0, 8.0);
        self.own.aim(now, offset + self.lead);
        self.view.aim(now, offset - self.behind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_finds_the_server_and_runs_ahead_of_it_by_what_the_server_needs() {
        let mut c = Clock::new(30);
        // 100 ms round trip; the server started 1,000 ticks ago. Depth follows the lead.
        let mut now = 5.0;
        for _ in 0..600 {
            let tick = 1000.0 + (now - 0.05) * 30.0;
            let depth = (c.lead - 1.5).max(0.0) as u8;
            c.on_snapshot(tick as u32, now, Some(0.1), depth);
            now += 1.0 / 30.0;
        }
        let truth = 1000.0 + now * 30.0;
        assert!((c.server_now(now) - truth).abs() < 1.0);
        assert!((3.0..5.5).contains(&c.lead), "lead {}", c.lead);
        assert!((c.own_tick(now) - (c.server_now(now) + c.lead - 1.0)).abs() < 0.3);
        assert!((3.0..5.0).contains(&(truth - c.view_tick(now))), "behind {}", truth - c.view_tick(now));
    }

    #[test]
    fn a_stalled_page_does_not_drag_the_clock_back() {
        let mut c = Clock::new(30);
        for k in 0..90 {
            c.on_snapshot(k, f64::from(k) / 30.0, Some(0.02), 2);
        }
        let before = c.server_now(4.0);
        // One second frozen, then thirty snapshots at once, all stamped late.
        for k in 90..104 {
            c.on_snapshot(k, 4.0, None, 2);
        }
        assert!((c.server_now(4.0) - before).abs() < 1.0);
    }
}
