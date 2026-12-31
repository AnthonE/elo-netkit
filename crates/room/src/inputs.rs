//! What a player sent, ready for the step it is for: each tick's input from a short buffer (or a
//! stand-in for one that never came), and each act done once, in order, at its tick.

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
    /// The newest packet's clock, and when it came (µs).
    pub echo: (u16, u64),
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
            echo: (0, 0),
        }
    }
}

impl<G: Game> Inputs<G> {
    /// A packet that came at `now_us`, with tick `next` about to be stepped (1 or later).
    pub fn take(&mut self, p: &InputPacket<G::Input, G::Act>, now_us: u64, next: u32) {
        for (back, i) in p.inputs[..p.n_inputs].iter().enumerate() {
            // Not one already stepped, nor one so far ahead it would push out a nearer.
            if let Some(t) = p.tick.checked_sub(back as u32)
                && t >= next
                && t - next < SLOTS - 2
            {
                self.held[(t % SLOTS) as usize] = (t, *i);
            }
        }
        for a in &p.acts[..p.n_acts] {
            if usize::from(a.seq.wrapping_sub(self.act_next)) < ACT_WINDOW {
                self.acts[usize::from(a.seq) % ACT_WINDOW] = Some(*a);
            }
        }
        self.echo = (p.time_ms, now_us);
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

    /// The next act due by tick `t`, if there is one.
    pub fn act(&mut self, t: u32) -> Option<G::Act> {
        let slot = &mut self.acts[usize::from(self.act_next) % ACT_WINDOW];
        let a = slot.filter(|a| a.seq == self.act_next && (a.tick <= t || a.tick > t + ACT_AHEAD))?;
        *slot = None;
        self.act_next = self.act_next.wrapping_add(1);
        Some(a.act)
    }

    /// Ticks after `t` whose input is in hand.
    pub fn depth(&self, t: u32) -> u8 {
        self.held.iter().filter(|(at, _)| *at > t).count() as u8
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
