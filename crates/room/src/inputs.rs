//! What a player sent, ready for the step it is for: each tick's input from a short buffer (or a
//! stand-in for one that never came), and each act done once, in order, at its tick or as soon
//! after as the seat's pace allows.
//!
//! The pace is kept in the server's own ticks, and what a seat didn't spend it keeps, up to all
//! the acts a page can hold: acts held up by a gap on the line are owed nothing extra when they
//! come, so whoever kept the pace as they made them is caught up at once.

use netkit_sim::Game;
use netkit_sim::wire::input::{InputPacket, Stamped};

const SLOTS: u32 = 64;
/// Acts held while an earlier one is missing.
const ACT_WINDOW: usize = 32;
/// An act stamped further ahead than this is done now: the player's clock has run away.
const ACT_AHEAD: u32 = 120;

pub struct Inputs<G: Game> {
    held: [(u32, G::Input); SLOTS as usize],
    last: G::Input,
    missed_run: u32,
    /// The last 30 ticks, a bit each: 1 where the input wasn't there in time.
    missed: u32,
    acts: [Option<Stamped<G::Act>>; ACT_WINDOW],
    /// The next act expected; every one before it is done.
    pub act_next: u16,
    /// What the seat may still spend on acts: an act costs a second's ticks, a tick brings
    /// [`Game::ACTS_A_SECOND`], and no more is kept than every act a page can hold would cost
    /// (`ACT_KEPT`). In whole numbers, so every machine paces alike.
    budget: u32,
    /// The tick the budget was last brought up to.
    paid: u32,
    /// The tick acts were last done at, and how many: no more than [`Game::ACTS_AT_ONCE`] in one.
    ran: (u32, u32),
    /// The act that is next is due and waits for the budget; and how many have, not yet told.
    waits: bool,
    deferred: u32,
    /// The newest packet's clock, and when it came (µs): none until one has come on this line.
    pub echo: Option<(u16, u64)>,
}

/// What became of a packet ([`Inputs::take`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// It had inputs, and every one was for a tick already stepped.
    pub late: bool,
    /// It had an input for a tick too far ahead to keep.
    pub ahead: bool,
    /// Acts in it numbered past the window, and so not kept.
    pub acts_past: u32,
}

impl<G: Game> Default for Inputs<G> {
    fn default() -> Self {
        Self {
            held: [(0, G::Input::default()); SLOTS as usize],
            last: G::Input::default(),
            missed_run: 0,
            missed: 0,
            acts: [None; ACT_WINDOW],
            act_next: 0,
            // As one who has just sat down: a tick's worth, not a long rest's.
            budget: Self::ACT_TICK * Self::ACT_COST,
            paid: 0,
            ran: (0, 0),
            waits: false,
            deferred: 0,
            echo: None,
        }
    }
}

impl<G: Game> Inputs<G> {
    const ACT_COST: u32 = if G::TICK_HZ == 0 { 1 } else { G::TICK_HZ };
    /// The most acts in one tick.
    const ACT_TICK: u32 = {
        // With nothing coming in, an act that waits would wait for ever: a drop by another name.
        assert!(G::ACTS_A_SECOND > 0, "ACTS_A_SECOND is at least 1: an act may wait, and is never dropped");
        if G::ACTS_AT_ONCE == 0 { 1 } else { G::ACTS_AT_ONCE }
    };
    /// The most budget kept. A page holds no more unconfirmed acts than the window here takes, so
    /// after any gap on the line what it held while keeping the pace is paid for already. Less,
    /// and a player who never went faster than the pace would be held behind it after every gap
    /// for as long as they went on playing. It is earned at the pace all the same: what a seat
    /// does over any stretch is the pace's share of it and at most this on top.
    const ACT_KEPT: u32 = {
        let acts = if Self::ACT_TICK > ACT_WINDOW as u32 { Self::ACT_TICK } else { ACT_WINDOW as u32 };
        acts.saturating_mul(Self::ACT_COST)
    };

    /// The player is on a new line: the inputs held were the old one's, and so was its clock.
    /// Their acts are as they were: those done stay done, those waiting wait, the next is
    /// numbered after them and the seat's pace goes on, so a page that sends again what it
    /// still holds has each done once, and a new line is no way past the pace.
    pub fn new_line(&mut self) {
        self.held = [(0, G::Input::default()); SLOTS as usize];
        (self.last, self.missed_run, self.missed, self.echo) = (G::Input::default(), 0, 0, None);
    }

    /// A packet that came at `now_us`, with tick `next` about to be stepped (1 or later).
    ///
    /// What it could not use is said, for the room to count: nothing here is dropped unseen.
    pub fn take(&mut self, p: &InputPacket<G::Input, G::Act>, now_us: u64, next: u32) -> Taken {
        let mut took = Taken { late: p.n_inputs > 0 && p.tick < next, ..Taken::default() };
        for (back, i) in p.inputs[..p.n_inputs].iter().enumerate() {
            // Not one already stepped, nor one so far ahead it would push out a nearer.
            let Some(t) = p.tick.checked_sub(back as u32).filter(|t| *t >= next) else { continue };
            if t - next < SLOTS - 2 {
                self.held[(t % SLOTS) as usize] = (t, *i);
            } else {
                took.ahead = true;
            }
        }
        for a in &p.acts[..p.n_acts] {
            let ahead = a.seq.wrapping_sub(self.act_next);
            if usize::from(ahead) < ACT_WINDOW {
                self.acts[usize::from(a.seq) % ACT_WINDOW] = Some(*a);
            } else if ahead < 1 << 15 {
                // (The other half of the numbers are acts done already, sent until that is known.)
                took.acts_past += 1;
            }
        }
        self.echo = Some((p.time_ms, now_us));
        took
    }

    /// The input for tick `t`: the player's, or one to stand in for it.
    pub fn input(&mut self, t: u32) -> G::Input {
        let (at, i) = self.held[(t % SLOTS) as usize];
        self.missed <<= 1;
        if at == t {
            self.missed_run = 0;
            self.last = i;
            i
        } else {
            self.missed |= 1;
            self.missed_run += 1;
            G::stand_in(&self.last, self.missed_run - 1)
        }
    }

    /// The next act due by tick `t` that the seat's pace allows, if there is one. One the pace
    /// holds back stays where it is, first in line, and is done at a later tick: the player's page
    /// sends it until it is.
    pub fn act(&mut self, t: u32) -> Option<G::Act> {
        let due = G::ACTS_A_SECOND.saturating_mul(t.saturating_sub(self.paid));
        self.budget = self.budget.saturating_add(due).min(Self::ACT_KEPT);
        self.paid = self.paid.max(t);
        if self.ran.0 != t {
            self.ran = (t, 0);
        }
        let slot = &mut self.acts[usize::from(self.act_next) % ACT_WINDOW];
        let a = slot.filter(|a| a.seq == self.act_next && (a.tick <= t || a.tick > t + ACT_AHEAD))?;
        // A tick's share is done: the rest of what is paid for goes on the next, a tick late and
        // not counted. That is a run of saved-up acts spread out, not a seat past its pace.
        if self.ran.1 >= Self::ACT_TICK {
            return None;
        }
        if self.budget < Self::ACT_COST {
            self.deferred += u32::from(!self.waits);
            self.waits = true;
            return None;
        }
        self.budget -= Self::ACT_COST;
        self.ran.1 += 1;
        self.waits = false;
        *slot = None;
        self.act_next = self.act_next.wrapping_add(1);
        Some(a.act)
    }

    /// Acts made to wait past their tick since this was last asked because their seat had spent
    /// all it had, each counted once.
    pub fn deferred(&mut self) -> u32 {
        core::mem::take(&mut self.deferred)
    }

    /// Ticks after `t` whose input is in hand.
    pub fn depth(&self, t: u32) -> u8 {
        self.held.iter().filter(|(at, _)| *at > t).count() as u8
    }

    /// How many ticks in a row, up to the last stepped, the player's input did not come in
    /// time for.
    pub fn stood_in(&self) -> u32 {
        self.missed_run
    }

    /// Of the last 30 ticks, how many had no input in time.
    pub fn missed(&self) -> u8 {
        (self.missed & ((1 << 30) - 1)).count_ones() as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toy::{Pick, Push, Toy};

    fn packet(tick: u32, acts: &[(u16, u32)]) -> InputPacket<Push, Pick> {
        let mut p = InputPacket::<Push, Pick> { tick, n_inputs: 1, ..Default::default() };
        p.inputs[0].x = 1.0;
        p.n_acts = acts.len();
        for (k, &(seq, tick)) in acts.iter().enumerate() {
            p.acts[k] = Stamped { seq, tick, act: Pick { what: u32::from(seq) } };
        }
        p
    }

    #[test]
    fn an_act_is_done_once_at_its_tick_however_often_it_arrives() {
        let mut s = Inputs::<Toy>::default();
        s.take(&packet(12, &[(1, 13)]), 0, 10);
        assert_eq!(s.act(10), None, "the first is missing");
        for _ in 0..3 {
            s.take(&packet(12, &[(0, 12), (1, 13)]), 0, 11);
        }
        assert_eq!(s.act(11), None, "not yet its tick");
        assert_eq!(s.act(12).map(|a| a.what), Some(0));
        assert_eq!(s.act(12), None);
        assert_eq!(s.act(13).map(|a| a.what), Some(1));
        s.take(&packet(14, &[(0, 12), (1, 13)]), 0, 14);
        assert_eq!(s.act(14), None, "never twice");
        s.take(&packet(20, &[(2, 15)]), 0, 20);
        assert_eq!(s.act(20).map(|a| a.what), Some(2), "late is done at once");
    }

    #[test]
    fn acts_faster_than_the_pace_wait_in_order_and_none_is_lost() {
        let mut s = Inputs::<Toy>::default();
        let mut done = vec![];
        // Sixty-four, as fast as the window takes them, all due at once.
        for t in 1..=400u32 {
            let next = s.act_next;
            for first in (0..32).step_by(8) {
                let acts: Vec<_> = (first..first + 8)
                    .map(|k| next.wrapping_add(k))
                    .filter(|q| *q < 64)
                    .map(|q| (q, 1))
                    .collect();
                s.take(&packet(t, &acts), 0, t);
            }
            let before = done.len();
            while let Some(a) = s.act(t) {
                done.push((a.what, t));
            }
            assert!(done.len() - before <= Toy::ACTS_AT_ONCE as usize, "tick {t}");
        }
        assert_eq!(done.iter().map(|d| d.0).collect::<Vec<_>>(), (0..64).collect::<Vec<_>>());
        // Four at once, then one every three ticks: ten a second at thirty ticks.
        assert_eq!(done[3].1, 1);
        for (k, d) in done.iter().enumerate().skip(4) {
            assert_eq!(d.1, 3 * (k as u32 - 3), "act {k}");
        }
        assert_eq!(s.deferred(), 60, "each that waited, once");
        assert_eq!(s.deferred(), 0);
    }

    #[test]
    fn a_seat_that_rested_has_what_a_page_can_hold_saved_up_and_no_more() {
        let mut s = Inputs::<Toy>::default();
        let mut done = vec![];
        // After the longest rest, a flood: the window kept full, every act due.
        for t in 9_000..9_100u32 {
            let acts: Vec<_> = (0..8).map(|k| (s.act_next.wrapping_add(k), 1)).collect();
            for first in [0, 8, 16, 24] {
                let acts: Vec<_> = acts.iter().map(|a| (a.0 + first, 1)).collect();
                s.take(&packet(t, &acts), 0, t);
            }
            let before = done.len();
            while let Some(a) = s.act(t) {
                done.push((a.what, t));
            }
            assert!(done.len() - before <= Toy::ACTS_AT_ONCE as usize, "tick {t}: a tick's share");
        }
        assert_eq!(done.iter().map(|d| d.0).collect::<Vec<_>>(), (0..done.len() as u32).collect::<Vec<_>>());
        // Thirty-two saved, four a tick, then the pace's ten a second over the 100 ticks.
        assert_eq!(done[31].1, 9_007);
        assert_eq!(done.len(), 32 + 100 / 3);
        // One done alone, at the pace, is done at its tick and counted nowhere.
        let mut s = Inputs::<Toy>::default();
        s.take(&packet(100, &[(0, 6), (1, 100)]), 0, 6);
        assert_eq!(s.act(6).map(|a| a.what), Some(0));
        assert_eq!(s.act(99), None, "not yet its tick: that is not waiting on the pace");
        assert_eq!(s.act(100).map(|a| a.what), Some(1));
        assert_eq!(s.deferred(), 0);
    }

    #[test]
    fn saved_up_acts_spread_over_ticks_are_not_counted_as_past_the_pace() {
        let mut s = Inputs::<Toy>::default();
        // Ten made at the pace behind a gap of a second, all arriving together.
        let late: Vec<_> = (0..8).map(|k| (k, 40 + 3 * u32::from(k))).collect();
        s.take(&packet(70, &late), 0, 70);
        assert_eq!((0..9).filter_map(|_| s.act(70)).count(), 4);
        assert_eq!((0..9).filter_map(|_| s.act(71)).count(), 4);
        assert_eq!(s.deferred(), 0);
    }

    #[test]
    fn a_missing_input_is_stood_in_for_then_let_go() {
        let mut s = Inputs::<Toy>::default();
        s.take(&packet(5, &[]), 0, 5);
        assert_eq!(s.depth(4), 1);
        assert_eq!(s.input(5).x, 1.0);
        for t in 6..10 {
            assert_eq!(s.input(t).x, 1.0);
        }
        assert_eq!(s.input(10).x, 0.0);
        assert_eq!((s.missed(), s.depth(10)), (5, 0));
        s.take(&packet(9, &[]), 0, 11);
        s.take(&packet(500, &[]), 0, 11);
        assert_eq!(s.depth(10), 0, "the past and the far future are refused");
    }
}
