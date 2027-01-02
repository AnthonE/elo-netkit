//! Rooms and clients over a bad line: 100 ms there and back, ±20 ms of jitter, one datagram in
//! twenty lost each way. No sockets and no real time, so it runs in a moment and is the same
//! every time. (The line is the rig's: `rig/mod.rs`.)

mod rig;

use netkit_room::Room;
use netkit_room::toy::{Me, Pick, Push, SEATS, Toy, wander};
use netkit_sim::{Game, Record, Shown, Slate, View};
use rig::{Rig, Shape};

struct World {
    rig: Rig<Toy>,
    /// What the player was at each tick, and what they could see: the truth.
    truth: Vec<[Me; SEATS]>,
    saw: Vec<Vec<Vec<Option<Vec<u32>>>>>,
}

fn see(room: &Room<Toy>, seat: usize) -> Vec<Option<Vec<u32>>> {
    let mut s = Slate::new::<Toy>();
    room.game().view(seat, &mut View::new(&mut s, &mut Shown::new::<Toy>()));
    (0..Toy::MAX_ENTITIES).map(|k| s.get(k).map(|w| w.0.to_vec())).collect()
}

impl World {
    fn new(people: usize, bots: bool, loss: f32, jitter: f32) -> Self {
        let mut rig = Rig::new(Room::<Toy>::new(7, bots), 99);
        (0..people).for_each(|_| _ = rig.join(Shape::lossy(50.0, jitter, loss)));
        rig.held = Box::new(|seat, newest| wander(newest, seat));
        World { truth: vec![rig.room.game().at], saw: vec![vec![]], rig }
    }

    /// One server tick, with two frames on each page in it.
    fn tick(&mut self) {
        self.rig.tick();
        self.truth.push(self.rig.room.game().at);
        self.saw.push(self.rig.pages.iter().map(|p| see(&self.rig.room, p.seat)).collect());
    }
}

#[test]
fn a_player_is_where_they_predicted_and_every_act_is_done_once() {
    let mut w = World::new(4, true, 0.05, 20.0);
    let mut done = [0u32; 4];
    let (mut off, mut heard) = (vec![], vec![0u32; 4]);
    for n in 0..3_600 {
        if n > 60 && n % 20 == 0 && n < 3_400 {
            for (k, c) in w.rig.pages.iter_mut().enumerate() {
                done[k] += 1;
                assert!(c.client.act(Pick { what: done[k] }));
            }
        }
        w.tick();
        for (k, c) in w.rig.pages.iter_mut().enumerate() {
            while c.client.event(w.rig.now).is_some() {
                heard[k] += 1;
            }
        }
        if n > 150 {
            off.extend(w.rig.pages.iter().map(|c| c.client.health().correction));
        }
    }
    off.sort_by(f32::total_cmp);
    let p = |q: f64| off[(off.len() as f64 * q) as usize];
    println!("corrections: p50 {} p99 {} worst {}", p(0.5), p(0.99), p(0.9999));
    assert!(p(0.98) == 0.0, "98 of 100 snapshots change nothing: {}", p(0.98));
    assert!(p(0.9999) < 1.0);
    let all: u32 = done.iter().sum();
    assert_eq!(w.rig.room.game().picks, all, "each act once");
    assert!(heard.iter().all(|h| *h == all), "each event once, to each player: {heard:?} of {all}");
    let s = w.rig.room.stats();
    println!(
        "{:.1} KB/s down a player, {:.1} records a snapshot",
        s.bytes as f64 / 120.0 / 4.0 / 1e3,
        s.records as f64 / s.datagrams as f64
    );
    assert_eq!((s.malformed, s.events_dropped), (0, 0));
    // An honest player on a bad line is refused nothing and loses nothing: every count of a
    // fault is still 0. And on this line none of pressure moves either: each packet carries the
    // inputs before its own, so one lost or late is covered, and everything fits in its tick.
    assert_eq!(faults(s), [0; 7], "{s:?}");
    assert_eq!((s.inputs_late, s.events_held, s.records_held), (0, 0, 0), "{s:?}");
}

/// The counts that an honest player never moves, whatever their line: what was not a packet of a
/// page's, what was outside its windows, and what was dropped or put off for being too much.
fn faults(s: &netkit_room::Stats) -> [u64; 7] {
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

#[test]
fn an_honest_match_on_a_clean_line_moves_no_count_of_a_drop_or_a_refusal() {
    let mut w = World::new(4, true, 0.0, 0.0);
    let mut done = 0;
    for n in 0..1_800 {
        if n > 60 && n % 20 == 0 {
            done += 1;
            w.rig.pages.iter_mut().for_each(|c| assert!(c.client.act(Pick { what: done })));
        }
        w.tick();
    }
    let s = w.rig.room.stats();
    assert_eq!(faults(s), [0; 7], "{s:?}");
    // Nor any of pressure: nothing came late, and everything fitted in its tick.
    assert_eq!((s.inputs_late, s.events_held, s.records_held), (0, 0, 0), "{s:?}");
    assert!(s.datagrams >= 1_800 * 4 && w.rig.room.game().picks >= (done - 2) * 4);
}

/// How often a player was not where their page said they would be, over a line that loses `loss`:
/// the page's guess for each tick, made before the server had stepped it, against what the server did.
fn wrong_guesses(loss: f32) -> f64 {
    let mut w = World::new(4, true, loss, 20.0);
    let mut guesses = vec![];
    for n in 0..1_800 {
        w.tick();
        for c in &w.rig.pages {
            let tick = c.client.ticks().1;
            if n > 150 {
                assert!(tick > w.rig.room.tick(), "the page runs ahead");
                guesses.push((c.seat, tick as usize, c.client.me_now().unwrap()));
            }
        }
    }
    let judged = guesses.iter().filter(|g| g.1 < w.truth.len());
    let wrong = judged.clone().filter(|(s, t, me)| (w.truth[*t][*s].x, w.truth[*t][*s].y) != (me.x, me.y));
    wrong.count() as f64 / judged.count() as f64
}

#[test]
fn the_guess_is_right_to_the_bit_and_this_test_can_tell() {
    let (good, awful) = (wrong_guesses(0.05), wrong_guesses(0.7));
    println!("wrong guesses: {good:.4} at 5% lost, {awful:.4} at 70%");
    assert!(good < 0.01, "{good}");
    assert!(awful > 0.02, "a line that bad must show, or nothing is being measured: {awful}");
}

#[test]
fn a_page_never_holds_what_its_player_could_not_see() {
    let mut w = World::new(4, true, 0.05, 20.0);
    let mut checked = 0u64;
    for _ in 0..3_000 {
        w.tick();
        for (k, c) in w.rig.pages.iter().enumerate() {
            for (id, tick, e) in c.client.newest_things() {
                let then = w.saw[tick as usize][k][id].as_ref();
                let then = then.unwrap_or_else(|| panic!("seat {k} holds {id}, hidden at {tick}"));
                assert_eq!(e, <Toy as Game>::Entity::from_words(&pad(then)), "and exactly as it was");
                checked += 1;
            }
        }
    }
    assert!(checked > 50_000, "{checked}");
}

#[test]
fn once_all_is_still_every_page_has_it_all_and_it_costs_nothing() {
    for loss in [0.0, 0.3] {
        let mut w = World::new(3, false, loss, 30.0);
        for _ in 0..600 {
            w.tick();
        }
        // They stop. The rocks that roll go on rolling, so look past those.
        w.rig.held = Box::new(|_, _| Push::default());
        for _ in 0..200 {
            w.tick();
        }
        let tick = w.rig.room.tick() as usize;
        for (k, c) in w.rig.pages.iter().enumerate() {
            let has: Vec<_> =
                c.client.newest_things().map(|t| t.0).filter(|id| !(16..22).contains(id)).collect();
            let should: Vec<_> = (0..Toy::MAX_ENTITIES)
                .filter(|id| w.saw[tick][k][*id].is_some() && !(16..22).contains(id))
                .collect();
            assert_eq!(has, should, "seat {k}, {loss} lost: nothing missing and no ghosts");
        }
        let before = *w.rig.room.stats();
        for _ in 0..300 {
            w.tick();
        }
        let s = w.rig.room.stats();
        let a_snapshot = (s.bytes - before.bytes) as f64 / (s.datagrams - before.datagrams) as f64;
        println!("{a_snapshot:.1} bytes a snapshot at rest, {loss} lost");
        assert!(a_snapshot < 60.0, "{a_snapshot}");
    }
}

#[test]
fn others_move_smoothly_through_loss() {
    let mut w = World::new(2, true, 0.05, 20.0);
    let mut last: Vec<Option<(f32, f32, f32)>> = vec![None; Toy::MAX_ENTITIES];
    let (mut frames, mut lurches) = (0u32, 0u32);
    for n in 0..3_000 {
        w.tick();
        let mut now = vec![None; Toy::MAX_ENTITIES];
        for (id, e) in w.rig.pages[0].client.things(w.rig.now) {
            now[id] = Some((e.x, e.y, if e.kind == 0 { 0.2 } else { 0.9 }));
        }
        for (a, b) in last.iter().zip(&now) {
            if let (Some(a), Some(b), true) = (a, b, n > 150) {
                frames += 1;
                // This is a tick apart: a walker goes 0.2 and a rock 0.9. Twice that is a lurch.
                lurches += u32::from((a.0 - b.0).hypot(a.1 - b.1) > 2.0 * b.2);
            }
        }
        last = now;
    }
    println!("{lurches} lurches in {frames}");
    assert!(f64::from(lurches) < f64::from(frames) * 0.002);
}

#[test]
fn a_seat_taken_again_starts_clean() {
    let mut w = World::new(1, true, 0.0, 0.0);
    for _ in 0..90 {
        w.tick();
    }
    let seat = w.rig.pages[0].seat;
    w.rig.room.leave(seat);
    assert_eq!(w.rig.room.people(), 0);
    // The same page, seated again (a dropped line): its old stream's datagrams are still about.
    w.rig.pages[0].seat = w.rig.room.join().unwrap();
    for _ in 0..90 {
        w.tick();
    }
    let (k, c) = (0, &w.rig.pages[0].client);
    assert!(c.me(w.rig.now).is_some() && c.newest_things().count() > 0);
    let tick = w.rig.room.tick() as usize;
    assert!(w.saw[tick][k].iter().flatten().count() > 0);
}

fn pad(w: &[u32]) -> [u32; 32] {
    let mut out = [0; 32];
    out[..w.len()].copy_from_slice(w);
    out
}
