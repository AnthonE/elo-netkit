//! Tag, with coins to pick up, a shield to buy with them, and tall grass to hide in. It is small
//! and uses every part of the kit once, to be read and then replaced by yours.

use netkit_sim::math::hypot;
use netkit_sim::{Events, Game, Hasher, Pcg32, Salt, View, Who, record};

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
/// Someone you were shown is kept this much longer: from further off, and this far into the
/// grass. So nobody at the edge of either comes and goes with every step, and nobody is hidden
/// from all until they are this deep: the page tells them so only there.
const KEEP: f32 = 1.0;
/// No coin lies nearer the middle of a patch than this: further than anyone in the grass can
/// reach, so a coin that goes never says someone is in there.
const COIN_CLEAR: f32 = GRASS + 2.0 * RADIUS + 0.5;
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

/// What is rolled by the room's salt, a number each: where someone who joins stands, and where
/// a coin that was taken lies next. Nobody can work either out from where the others fell,
/// as they could the rolls of dice kept in the game.
const JOINS: u32 = 1;
const NEXT_COIN: u32 = 2;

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

#[derive(Clone)]
pub struct Tag {
    players: [Player; Tag::SEATS],
    coins: [(f32, f32); COINS],
    /// No tags until this tick.
    safe_until: u32,
    tick: u32,
    /// The room's secret: see [`JOINS`].
    salt: Salt,
}

/// How far from the middle of the nearest patch of grass.
fn from_grass(x: f32, y: f32) -> f32 {
    hypot(x.max(-x) - GRASS_AT, y.max(-y) - GRASS_AT)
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

    /// Whether `seat` can see `other`: not in tall grass, unless right beside them. Someone
    /// seen already is seen `into` the grass, and from `reach` further off ([`KEEP`], or 0).
    fn sees(&self, seat: usize, other: usize, into: f32, reach: f32) -> bool {
        let o = &self.players[other].me;
        from_grass(o.x, o.y) >= GRASS - into || self.apart(seat, other) < RUSTLE + reach
    }
}

fn anywhere(dice: &mut Pcg32) -> (f32, f32) {
    let edge = FIELD - RADIUS;
    (dice.between(-edge, edge), dice.between(-edge, edge))
}

/// Somewhere for a coin: in the open.
fn coin_spot(dice: &mut Pcg32) -> (f32, f32) {
    loop {
        let (x, y) = anywhere(dice);
        if from_grass(x, y) >= COIN_CLEAR {
            return (x, y);
        }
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
        ("hidden", GRASS - KEEP),
        ("shield_cost", SHIELD_COST as f32),
        ("COIN", COIN as f32),
        ("BUY_SHIELD", BUY_SHIELD as f32),
    ];
    type Input = Stick;
    type Act = Do;
    type Me = Me;
    type Entity = Thing;
    type Event = Caught;

    /// The coins everyone sees as the match begins are laid out from the seed.
    fn new(seed: u64) -> Self {
        let mut dice = Pcg32::new(seed, 0);
        Tag {
            players: [Player::default(); Self::SEATS],
            coins: std::array::from_fn(|_| coin_spot(&mut dice)),
            safe_until: 0,
            tick: 0,
            salt: Salt::default(),
        }
    }

    fn salted(&mut self, salt: Salt) {
        self.salt = salt;
    }

    fn join(&mut self, seat: usize, who: Who) {
        let (x, y) = anywhere(&mut self.salt.dice(self.tick, JOINS, seat as u32));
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
                self.coins[c] = coin_spot(&mut self.salt.dice(self.tick, NEXT_COIN, c as u32));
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

    /// A catch names two players: it is heard by them, and by whoever can see both. Told to
    /// everyone, it would say who is in the grass. `hears` can't ask what a seat was shown, so
    /// it is whoever could have been shown both at the grass's edge ([`KEEP`] into it), and
    /// someone deeper, on a page only for having been beside it a moment ago, is not seen.
    ///
    /// The name is kept back, not the catch: whoever sees one of the two sees them turn it,
    /// or shielded, and knows someone is beside them in the grass. That is left so here; a
    /// game that minds would keep `it` back too.
    fn hears(&self, seat: usize, e: &Caught) -> Option<Caught> {
        let known = |k: u32| k as usize == seat || self.sees(seat, k as usize, KEEP, 0.0);
        (known(e.by) && known(e.who)).then_some(*e)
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

    /// Who is in the grass is left out, so no page has them to find. Someone shown last tick
    /// is kept a little longer (`see.was`), or they flicker at the grass's edge.
    fn view(&self, seat: usize, see: &mut View<'_, Thing>) {
        for (k, p) in self.players.iter().enumerate() {
            let keep = if see.was(k) { KEEP } else { 0.0 };
            if let Some(who) = p.who.filter(|_| k != seat && self.sees(seat, k, keep, keep)) {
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
        let others = (0..Self::SEATS)
            .filter(|&k| k != seat && self.players[k].who.is_some() && self.sees(seat, k, 0.0, 0.0));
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
        let worried = it != seat && self.sees(seat, it, 0.0, 0.0) && self.apart(seat, it) < 5.0;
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
        h.u64(u64::from(self.tick)).u64(u64::from(self.safe_until)).finish()
    }
}

netkit_web::export!(Mine);

#[cfg(test)]
mod tests {
    use super::*;
    use netkit_room::leaks::{Rule, blind, gate};
    use netkit_room::{Room, seen};
    use netkit_sim::{Shown, Slate};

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

    /// A match written down plays again to the same `hash`, second by second: people who come,
    /// lose their lines and go, among bots. (What it can't tell is state `hash` leaves out.)
    #[test]
    fn a_match_written_down_plays_again_the_same() {
        let mut room = Room::<Tag>::salted(5, Salt::new([7; 16]), true, true);
        let mut tape = vec![];
        for n in 0..3_000 {
            match n % 700 {
                100 | 150 | 200 => _ = room.join(),
                300 => room.hold(0),
                400 => _ = room.back(0),
                500 => (0..3).for_each(|seat| room.leave(seat)),
                _ => {}
            }
            room.step();
            tape.extend_from_slice(room.tape());
            room.took(usize::MAX);
        }
        room.end();
        tape.extend_from_slice(room.tape());
        let again = netkit_room::tape::replay::<Tag>(&tape).expect("the same match");
        assert_eq!((again.ticks, again.end), (3_000, netkit_room::tape::End::Finished));
    }

    /// Two rooms of one seed: the coins lie the same as they open, whatever their salts. Where
    /// the bots stand, and where each coin lies once it has been taken, is another roll in each.
    #[test]
    fn the_seed_lays_the_coins_out_and_the_salt_says_where_the_next_lies() {
        let room = |salt: u8| Room::<Tag>::salted(5, Salt::new([salt; 16]), true, false);
        let (mut a, mut b, mut same) = (room(1), room(2), room(1));
        assert_eq!(a.game().coins, b.game().coins);
        assert_eq!(a.game().coins, Tag::new(5).coins);
        assert!(
            (0..Tag::SEATS)
                .all(|k| (a.game().me(k).x, a.game().me(k).y) != (b.game().me(k).x, b.game().me(k).y))
        );
        for _ in 0..3_000 {
            [&mut a, &mut b, &mut same].into_iter().for_each(Room::step);
        }
        let moved = |g: &Tag| (0..COINS).filter(|&c| g.coins[c] != Tag::new(5).coins[c]).count();
        let apart = (0..COINS).filter(|&c| a.game().coins[c] == b.game().coins[c]).count();
        println!(
            "{} and {} of {COINS} coins were taken, and {apart} lie where the other room's do",
            moved(a.game()),
            moved(b.game())
        );
        assert!(moved(a.game()) > COINS / 2 && moved(b.game()) > COINS / 2 && apart < COINS / 4);
        assert_eq!(a.game().hash(), same.game().hash(), "and one salt is one match");
        // No coin the salt placed lies where the grass hides, any more than the first did.
        assert!(a.game().coins.iter().all(|&(x, y)| from_grass(x, y) >= COIN_CLEAR));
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

    /// What a seat may know, said from where everyone is and not from what `view` does. In the
    /// grass and not beside you is hidden: `into` the grass by more than someone may be and
    /// still be shown, and beside you is nearer than `RUSTLE + reach`.
    struct Fair;

    fn hidden(g: &Tag, seat: usize, k: usize, into: f32, reach: f32) -> bool {
        let (me, o) = (&g.players[seat].me, &g.players[k].me);
        let deep = hypot(o.x.abs() - GRASS_AT, o.y.abs() - GRASS_AT) < GRASS - into;
        k != seat && g.players[k].who.is_some() && deep && hypot(me.x - o.x, me.y - o.y) >= RUSTLE + reach
    }

    impl Rule<Tag> for Fair {
        fn thing(&self, g: &Tag, seat: usize, id: usize, _: &Thing) -> bool {
            match id.checked_sub(FIRST_COIN) {
                // Someone a seat was shown may be kept: a little into the grass, a little
                // further off.
                None => !hidden(g, seat, id, KEEP, KEEP),
                // A coin within a step's reach of anyone in the grass this seat isn't beside:
                // when it went, it would say they are there.
                Some(c) => !(0..Tag::SEATS).any(|k| {
                    let ((x, y), p) = (g.coins[c], &g.players[k].me);
                    hidden(g, seat, k, 0.0, 0.0) && hypot(p.x - x, p.y - y) < 2.0 * RADIUS + IT_SPEED * DT
                }),
            }
        }

        /// The page tells nobody they are hidden at the grass's edge, so a name there is no
        /// secret; deeper, only to whoever is beside them.
        fn event(&self, g: &Tag, seat: usize, e: &Caught) -> bool {
            !hidden(g, seat, e.by as usize, KEEP, 0.0) && !hidden(g, seat, e.who as usize, KEEP, 0.0)
        }
    }

    #[test]
    fn nobody_is_sent_what_they_may_not_know() {
        let kept = gate(&Fair, 1..9, 1_800);
        println!("{kept:?}");
        assert!(kept.things > 1_000 && kept.events > 10, "{kept:?}");
    }

    /// Whoever a seat can't see is put across their patch of grass, richer and shielded: the
    /// seat's bot holds and does the same.
    #[test]
    fn a_bot_is_the_same_whatever_it_cannot_see() {
        let mut room = Room::<Tag>::new(3, true);
        let mut tried = 0;
        for tick in 0..3_000 {
            room.step();
            if tick % 25 != 0 {
                continue;
            }
            let a = room.game();
            for (seat, k) in (0..Tag::SEATS).flat_map(|s| (0..Tag::SEATS).map(move |k| (s, k))) {
                let mut b = a.clone();
                let o = &mut b.players[k].me;
                (o.x, o.y) = (2.0 * GRASS_AT.copysign(o.x) - o.x, 2.0 * GRASS_AT.copysign(o.y) - o.y);
                (o.coins, o.shield, o.vx) = (o.coins + 7, SHIELD - o.shield, -o.vx);
                if hidden(a, seat, k, 0.0, 0.0) && hidden(&b, seat, k, 0.0, 0.0) {
                    blind(a, &b, seat);
                    tried += 1;
                }
            }
        }
        println!("a bot asked {tried} times with someone it can't see changed");
        assert!(tried > 1_000, "{tried}");
    }

    /// The one thing a bot does: with the coins for a shield and none on, whoever is it is in
    /// the grass 4.5 off, or across their patch. A bot that bought for the nearer would be one
    /// that knew.
    #[test]
    fn a_bot_buys_no_shield_for_someone_it_cannot_see() {
        let staged = |it: (f32, f32)| {
            let mut g = two((GRASS_AT, GRASS_AT - 6.5), it);
            g.make_it(1);
            g.players[0].me.coins = SHIELD_COST;
            g
        };
        let (a, b) = (staged((GRASS_AT, GRASS_AT - 2.0)), staged((GRASS_AT, GRASS_AT + 2.0)));
        assert!(a.apart(0, 1) < 5.0 && hidden(&a, 0, 1, 0.0, 0.0) && hidden(&b, 0, 1, 0.0, 0.0));
        blind(&a, &b, 0);
        assert_eq!(a.bot_act(0), None);
        let seen = staged((GRASS_AT, GRASS_AT - 3.0));
        assert_eq!(seen.bot_act(0), Some(Do { what: BUY_SHIELD }), "and does for one it can");
    }

    #[test]
    fn someone_seen_is_kept_a_little_into_the_grass_and_a_little_further_off() {
        let (mut slate, mut shown) = (Slate::new::<Tag>(), Shown::new::<Tag>());
        let mut shows = |a, b| {
            two(a, b).view(0, &mut View::new(&mut slate, &mut shown));
            slate.get(1).is_some()
        };
        let edge = GRASS_AT - GRASS;
        assert!(!shows((0.0, 0.0), (edge + 0.5, GRASS_AT)), "just inside, and never seen");
        assert!(shows((0.0, 0.0), (edge - 0.5, GRASS_AT)), "outside");
        assert!(shows((0.0, 0.0), (edge + 0.5, GRASS_AT)), "seen, and just inside");
        assert!(!shows((0.0, 0.0), (edge + 1.5, GRASS_AT)), "well inside");
        assert!(!shows((0.0, 0.0), (edge + 0.5, GRASS_AT)), "lost, and not found again there");
        assert!(shows((GRASS_AT, GRASS_AT - 3.5), (GRASS_AT, GRASS_AT)), "beside them");
        assert!(shows((GRASS_AT, GRASS_AT - 4.5), (GRASS_AT, GRASS_AT)), "seen, and a little further off");
        assert!(!shows((GRASS_AT, GRASS_AT - 5.5), (GRASS_AT, GRASS_AT)), "further still");
        assert!(!shows((GRASS_AT, GRASS_AT - 4.5), (GRASS_AT, GRASS_AT)));
    }

    /// A match of bots, every seat's view made each tick: the times someone came into it, as
    /// it is shown and as it would be by the grass and the rustle alone.
    #[test]
    fn bots_at_the_grass_come_and_go_less_for_being_kept() {
        let mut room = Room::<Tag>::new(5, true);
        let (mut slate, mut shown) = (Slate::new::<Tag>(), Vec::new());
        shown.resize_with(Tag::SEATS, Shown::new::<Tag>);
        let mut was = [[(false, false); Tag::SEATS]; Tag::SEATS];
        let (mut kept, mut plain) = (0, 0);
        for _ in 0..3_000 {
            room.step();
            let g = room.game();
            for (seat, k) in (0..Tag::SEATS).flat_map(|s| (0..Tag::SEATS).map(move |k| (s, k))) {
                if k == 0 {
                    g.view(seat, &mut View::new(&mut slate, &mut shown[seat]));
                }
                let now = (slate.get(k).is_some(), k != seat && g.sees(seat, k, 0.0, 0.0));
                kept += u32::from(now.0 && !was[seat][k].0);
                plain += u32::from(now.1 && !was[seat][k].1);
                was[seat][k] = now;
            }
        }
        println!(
            "100 s of 24 bots: someone came into a seat's view {kept} times, {plain} by the grass alone"
        );
        assert!(kept * 10 < plain * 9, "{kept} kept, {plain} plain");
    }
}
