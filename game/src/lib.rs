//! Tag, with coins to pick up, a shield to buy with them, and tall grass to hide in. It is small
//! and uses every part of the kit once, to be read and then replaced by yours.

use netkit_sim::math::hypot;
use netkit_sim::{Events, Game, Hasher, Pcg32, View, Who, record};

/// The one name the server, the tools and the page's build know the game by. Point it at yours.
pub use Tag as Mine;

/// Half the field's width, and a player's radius.
pub const FIELD: f32 = 24.0;
pub const RADIUS: f32 = 0.8;
/// Four round patches of tall grass, this far out each way, this wide.
pub const GRASS_AT: f32 = 12.0;
pub const GRASS: f32 = 5.0;
/// How near you must be to see someone in it.
const RUSTLE: f32 = 4.0;
const SPEED: f32 = 9.0;
/// Whoever is it runs a little faster.
const IT_SPEED: f32 = 10.0;
/// How quickly a player gets up to speed.
const GRIP: f32 = 8.0;
const DT: f32 = 1.0 / Tag::TICK_HZ as f32;
/// Ticks after a tag before the next.
const SAFE: u32 = 30;
const COINS: usize = 24;
/// What a shield costs, and the ticks it lasts.
pub const SHIELD_COST: u32 = 5;
const SHIELD: u32 = 90;

/// Entity numbers: players have their seat's, and coins come after.
const FIRST_COIN: usize = Tag::SEATS;
/// What a [`Thing`] is.
pub const PLAYER: u32 = 0;
pub const COIN: u32 = 1;

record! {
    /// What a player holds: a stick, each way from -1 to 1.
    pub struct Stick { x: range(-1.0, 1.0, 8), y: range(-1.0, 1.0, 8) }
}

record! {
    /// What a player does once. `BUY_SHIELD` is all there is; give yours a number each.
    pub struct Do { what: bits(3) }
}
pub const BUY_SHIELD: u32 = 1;

record! {
    /// A player, to themselves. What moves them is `float`, so their page moves them exactly as
    /// the server does.
    pub struct Me {
        x: float,
        y: float,
        vx: float,
        vy: float,
        it: flag,
        seat: bits(6),
        score: bits(16),
        coins: bits(8),
        /// Ticks of shield left.
        shield: bits(8),
        /// Who leads, and by what: everyone may know, seen or not.
        best: bits(16),
        best_seat: bits(6),
    }
}

record! {
    /// Anything in the world, to everyone else: a player or a coin. A coin leaves the rest empty,
    /// which costs a bit or two.
    pub struct Thing {
        kind: bits(1),
        x: range(-24.0, 24.0, 13),
        y: range(-24.0, 24.0, 13),
        it: flag,
        bot: flag,
        shield: flag,
    }
}

record! {
    /// Someone was caught.
    pub struct Caught { by: bits(6), who: bits(6) }
}

#[derive(Clone, Copy, Default)]
struct Player {
    me: Me,
    who: Option<Who>,
    /// Ticks they have not been it.
    free: u32,
}

pub struct Tag {
    players: [Player; Tag::SEATS],
    coins: [(f32, f32); COINS],
    /// No tags until this tick.
    safe_until: u32,
    tick: u32,
    rng: Pcg32,
}

fn in_grass(x: f32, y: f32) -> bool {
    hypot(x.max(-x) - GRASS_AT, y.max(-y) - GRASS_AT) < GRASS
}

impl Tag {
    fn it(&self) -> Option<usize> {
        self.players.iter().position(|p| p.me.it)
    }

    fn make_it(&mut self, seat: usize) {
        for (k, p) in self.players.iter_mut().enumerate() {
            p.me.it = k == seat;
        }
        self.safe_until = self.tick + SAFE;
    }

    fn apart(&self, a: usize, b: usize) -> f32 {
        let (a, b) = (&self.players[a].me, &self.players[b].me);
        hypot(a.x - b.x, a.y - b.y)
    }

    /// Whether `seat` can see `other`: not in tall grass, unless right beside them.
    fn sees(&self, seat: usize, other: usize) -> bool {
        let o = &self.players[other].me;
        !in_grass(o.x, o.y) || self.apart(seat, other) < RUSTLE
    }

    fn anywhere(&mut self) -> (f32, f32) {
        let edge = FIELD - RADIUS;
        (self.rng.between(-edge, edge), self.rng.between(-edge, edge))
    }
}

impl Game for Tag {
    const NAME: &'static str = "tag";
    const SEATS: usize = 24;
    const MAX_ENTITIES: usize = FIRST_COIN + COINS;
    const PAGE: &'static [(&'static str, f32)] = &[
        ("field", FIELD),
        ("radius", RADIUS),
        ("grass", GRASS),
        ("grass_at", GRASS_AT),
        ("shield_cost", SHIELD_COST as f32),
        ("COIN", COIN as f32),
        ("BUY_SHIELD", BUY_SHIELD as f32),
    ];
    type Input = Stick;
    type Act = Do;
    type Me = Me;
    type Entity = Thing;
    type Event = Caught;

    fn new(seed: u64) -> Self {
        let mut game = Tag {
            players: [Player::default(); Self::SEATS],
            coins: [(0.0, 0.0); COINS],
            safe_until: 0,
            tick: 0,
            rng: Pcg32::new(seed, 0),
        };
        for k in 0..COINS {
            game.coins[k] = game.anywhere();
        }
        game
    }

    fn join(&mut self, seat: usize, who: Who) {
        let (x, y) = self.anywhere();
        self.players[seat] =
            Player { me: Me { x, y, seat: seat as u32, ..Me::default() }, who: Some(who), free: 0 };
        if self.it().is_none() {
            self.make_it(seat);
        }
    }

    fn leave(&mut self, seat: usize) {
        let was_it = self.players[seat].me.it;
        self.players[seat] = Player::default();
        if was_it && let Some(next) = self.players.iter().position(|p| p.who.is_some()) {
            self.make_it(next);
        }
    }

    /// The server decides: a page may ask for what it can't afford, and nothing happens.
    fn act(&mut self, seat: usize, act: &Do, _: &mut Events<Caught>) {
        let me = &mut self.players[seat].me;
        if act.what == BUY_SHIELD && me.coins >= SHIELD_COST && me.shield == 0 {
            me.coins -= SHIELD_COST;
            me.shield = SHIELD;
        }
    }

    fn step(&mut self, inputs: &[Stick], events: &mut Events<Caught>) {
        self.tick += 1;
        for (p, i) in self.players.iter_mut().zip(inputs).filter(|(p, _)| p.who.is_some()) {
            Self::predict(&mut p.me, i);
            p.me.shield = p.me.shield.saturating_sub(1);
            p.free += u32::from(!p.me.it);
            p.me.score = p.free / Self::TICK_HZ;
        }
        for c in 0..COINS {
            let (x, y) = self.coins[c];
            let near = |p: &&mut Player| p.who.is_some() && hypot(p.me.x - x, p.me.y - y) < 2.0 * RADIUS;
            if let Some(p) = self.players.iter_mut().find(near) {
                p.me.coins = (p.me.coins + 1).min(99);
                self.coins[c] = self.anywhere();
            }
        }
        if let Some(it) = self.it().filter(|_| self.tick >= self.safe_until) {
            let caught = (0..Self::SEATS).find(|&k| {
                let p = &self.players[k];
                k != it && p.who.is_some() && p.me.shield == 0 && self.apart(it, k) < 2.0 * RADIUS
            });
            if let Some(who) = caught {
                self.make_it(who);
                // No tag-backs: long enough to get away.
                self.players[it].me.shield = SHIELD;
                events.all(Caught { by: it as u32, who: who as u32 });
            }
        }
        // (The first of those level.)
        let best = (0..Self::SEATS).rev().max_by_key(|&k| self.players[k].me.score).unwrap_or(0);
        let score = self.players[best].me.score;
        for p in &mut self.players {
            (p.me.best, p.me.best_seat) = (score, best as u32);
        }
    }

    /// How a player moves. `step` calls this too, so there is one answer.
    fn predict(me: &mut Me, i: &Stick) {
        let long = hypot(i.x, i.y).max(1.0);
        let top = if me.it { IT_SPEED } else { SPEED };
        let to = |v: f32, stick: f32| v + (stick / long * top - v) * (GRIP * DT);
        (me.vx, me.vy) = (to(me.vx, i.x), to(me.vy, i.y));
        let edge = FIELD - RADIUS;
        me.x = (me.x + me.vx * DT).clamp(-edge, edge);
        me.y = (me.y + me.vy * DT).clamp(-edge, edge);
    }

    /// Who is in the grass is left out, so no page has them to find.
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        for (k, p) in self.players.iter().enumerate() {
            if let Some(who) = p.who.filter(|_| k != seat && self.sees(seat, k)) {
                let m = &p.me;
                let (bot, shield) = (who == Who::Bot, m.shield > 0);
                see.put(k, &Thing { kind: PLAYER, x: m.x, y: m.y, it: m.it, bot, shield });
            }
        }
        for (k, &(x, y)) in self.coins.iter().enumerate() {
            see.put(FIRST_COIN + k, &Thing { kind: COIN, x, y, ..Thing::default() });
        }
    }

    fn me(&self, seat: usize) -> Me {
        self.players[seat].me
    }

    fn bot(&self, seat: usize) -> Stick {
        let me = &self.players[seat].me;
        // Only who a player here could see, or it cheats.
        let others =
            (0..Self::SEATS).filter(|&k| k != seat && self.players[k].who.is_some() && self.sees(seat, k));
        let towards = |x: f32, y: f32| {
            let (dx, dy) = (x - me.x, y - me.y);
            let d = hypot(dx, dy).max(0.01);
            (dx / d, dy / d)
        };
        let (x, y) = if me.it {
            // After whoever is nearest and can be caught.
            let near = others
                .filter(|&k| self.players[k].me.shield == 0)
                .min_by(|&a, &b| self.apart(seat, a).total_cmp(&self.apart(seat, b)));
            near.map_or((0.0, 0.0), |k| towards(self.players[k].me.x, self.players[k].me.y))
        } else if let Some(it) = others.clone().find(|&k| self.players[k].me.it && self.apart(seat, k) < 9.0)
        {
            // Away, and off the walls, or the corners fill up.
            let (x, y) = towards(self.players[it].me.x, self.players[it].me.y);
            (-x - me.x / FIELD, -y - me.y / FIELD)
        } else {
            // To a coin of their own choosing, so they don't all want the same one.
            let (x, y) = self.coins[(seat * 7 + (self.tick / 90) as usize) % COINS];
            towards(x, y)
        };
        Stick { x, y }
    }

    fn bot_act(&self, seat: usize) -> Option<Do> {
        let me = &self.players[seat].me;
        let it = self.it()?;
        let worried = it != seat && self.sees(seat, it) && self.apart(seat, it) < 5.0;
        (worried && me.shield == 0 && me.coins >= SHIELD_COST).then_some(Do { what: BUY_SHIELD })
    }

    /// Someone new in a seat, or a coin put somewhere else, is there at once.
    fn jumped(a: &Thing, b: &Thing) -> bool {
        a.kind == COIN || hypot(a.x - b.x, a.y - b.y) > 4.0
    }

    fn me_jumped(a: &Me, b: &Me) -> bool {
        hypot(a.x - b.x, a.y - b.y) > 4.0
    }

    fn hash(&self) -> u64 {
        let mut h = Hasher::default();
        for p in &self.players {
            h.record(&p.me).u64(u64::from(p.free));
        }
        for (x, y) in &self.coins {
            h.f32(*x).f32(*y);
        }
        h.u64(u64::from(self.tick)).u64(u64::from(self.safe_until)).dice(&self.rng).finish()
    }
}

netkit_web::export!(Mine);

#[cfg(test)]
mod tests {
    use super::*;
    use netkit_room::{Room, seen};

    /// Two people and nobody else, put where a test wants them.
    fn two(a: (f32, f32), b: (f32, f32)) -> Tag {
        let mut g = Tag::new(1);
        for (seat, (x, y)) in [a, b].into_iter().enumerate() {
            g.join(seat, Who::Person);
            (g.players[seat].me.x, g.players[seat].me.y) = (x, y);
        }
        g
    }

    #[test]
    fn there_is_always_one_it_and_bots_catch_each_other_and_buy() {
        let mut room = Room::<Tag>::new(1, true);
        let (mut was, mut had, mut tags, mut bought) = (room.game().it(), 0, 0, 0);
        for _ in 0..3_000 {
            room.step();
            let g = room.game();
            assert_eq!(g.players.iter().filter(|p| p.me.it).count(), 1);
            tags += u32::from(g.it() != was);
            let coins = g.players.iter().map(|p| p.me.coins).sum::<u32>();
            bought += u32::from(coins + SHIELD_COST <= had + 2);
            had = coins;
            was = g.it();
        }
        assert!(tags > 10 && bought > 3, "{tags} tags and {bought} shields bought in a hundred seconds");
        println!("{tags} tags, {bought} shields");
    }

    #[test]
    fn grass_hides_whoever_is_not_beside_you() {
        let sees = |a, b| seen(&two(a, b), 0).iter().any(|(id, _)| *id == 1);
        assert!(sees((0.0, 0.0), (6.0, 0.0)), "in the open");
        assert!(!sees((0.0, 0.0), (12.0, 12.0)), "in the grass");
        assert!(sees((12.0, 9.0), (12.0, 12.0)), "in the grass, right there");
        assert!(!sees((-12.0, -12.0), (12.0, 12.0)), "from other grass");
    }

    #[test]
    fn a_shield_costs_coins_and_keeps_you_free_for_a_while() {
        let mut g = two((0.0, 0.0), (1.0, 0.0));
        let mut ev = Events::with_room_for(8);
        let buy = Do { what: BUY_SHIELD };
        g.act(1, &buy, &mut ev);
        assert_eq!(g.me(1).shield, 0, "with no coins, nothing");
        g.players[1].me.coins = 7;
        g.act(1, &buy, &mut ev);
        g.act(1, &buy, &mut ev);
        assert_eq!((g.me(1).coins, g.me(1).shield), (2, SHIELD), "once, though asked twice");
        g.coins = [(-20.0, -20.0); COINS];
        for _ in 0..SHIELD - 1 {
            g.step(&[Stick::default(); Tag::SEATS], &mut ev);
        }
        assert!(g.me(0).it);
        g.step(&[Stick::default(); Tag::SEATS], &mut ev);
        assert!(g.me(1).it, "then it wears off");
    }

    #[test]
    fn who_leaves_while_it_hands_it_on() {
        let mut room = Room::<Tag>::new(1, false);
        let (a, b) = (room.join().unwrap(), room.join().unwrap());
        assert_eq!(room.game().it(), Some(a));
        room.leave(a);
        assert_eq!(room.game().it(), Some(b));
        room.leave(b);
        assert_eq!(room.game().it(), None);
    }
}
