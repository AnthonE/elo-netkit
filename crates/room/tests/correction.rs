//! A player put right by the server is eased there, and never from further off than they could
//! have gone themselves: a game that says nothing of jumps (`me_jumped`) still has a respawn
//! drawn at once, not as a slide across the map.

mod rig;

use netkit_room::Room;
use netkit_sim::{Events, Game, View, record};
use rig::{Rig, Shape};

record! { struct Go { x: range(-1.0, 1.0, 8), y: range(-1.0, 1.0, 8) } }
record! { struct Hop { far: range(-400.0, 400.0, 16), aside: range(-400.0, 400.0, 16) } }
record! { struct At { x: float, y: float } }
record! { struct Nil { x: bits(1) } }

/// Walkers, 6 units a second each way, whom the server puts `far` along and `aside` when they ask:
/// nothing their page foresees. It has no `me_jumped`.
struct Hopper([At; 2]);

const WALK: f32 = 6.0;

impl Game for Hopper {
    const NAME: &'static str = "hopper";
    const SEATS: usize = 2;
    const MAX_ENTITIES: usize = 2;
    type Input = Go;
    type Act = Hop;
    type Me = At;
    type Entity = Nil;
    type Event = ();

    fn new(_: u64) -> Self {
        Hopper([At::default(); 2])
    }
    fn act(&mut self, seat: usize, a: &Hop, _: &mut Events<()>) {
        self.0[seat].x += a.far;
        self.0[seat].y += a.aside;
    }
    fn step(&mut self, inputs: &[Go], _: &mut Events<()>) {
        self.0.iter_mut().zip(inputs).for_each(|(me, i)| Self::predict(me, i));
    }
    fn view(&self, _: usize, _: &mut View<'_, Nil>) {}
    fn me(&self, seat: usize) -> At {
        self.0[seat]
    }
    fn predict(me: &mut At, i: &Go) {
        me.x += i.x * WALK / Self::TICK_HZ as f32;
        me.y += i.y * WALK / Self::TICK_HZ as f32;
    }
    fn hash(&self) -> u64 {
        0
    }
}

/// A player walks for three seconds, then is put `far` along `times` times, a tenth of a second
/// apart. The furthest they were then drawn from where their page has them, and the most they
/// were drawn to move in one frame.
fn hopped(shape: Shape, far: f32, times: u32) -> (f32, f32) {
    let mut rig = Rig::new(Room::<Hopper>::new(1, false), 4);
    rig.held = Box::new(|_, _| Go { x: 1.0, y: 0.0 });
    let p = rig.join(shape);
    rig.ticks(90);
    let (mut off, mut moved, mut last) = (0.0f32, 0.0f32, None::<f32>);
    for t in 0..120 {
        let mut hop = t % 3 == 0 && t / 3 < times;
        rig.tick_with(|rig, k| {
            let c = &mut rig.pages[k].client;
            if std::mem::take(&mut hop) {
                assert!(c.act(Hop { far, aside: 0.0 }));
            }
            let (drawn, has) = (c.me(rig.now).unwrap().x, c.me_now().unwrap().x);
            off = off.max((drawn - has).abs());
            moved = moved.max(last.map_or(0.0, |l| (drawn - l).abs()));
            last = Some(drawn);
        });
    }
    let (s, c) = (rig.room.stats(), &rig.pages[p].client);
    assert_eq!((s.malformed, c.acts_waiting()), (0, 0));
    // Wherever they were drawn meanwhile, they end where the server has them.
    let (drawn, is) = (c.me(rig.now).unwrap().x, rig.room.game().0[rig.pages[p].seat].x);
    assert!((drawn - is).abs() < 3.0 * WALK, "{drawn} {is}");
    (off, moved)
}

const STEADY: Shape = Shape::clean(50.0);
/// 300 ms there and back, uneven, three in a hundred lost.
const BAD: Shape = Shape::lossy(150.0, 25.0, 0.03);

#[test]
fn a_respawn_is_drawn_at_once_in_a_game_that_never_said_what_a_jump_is() {
    for shape in [STEADY, BAD] {
        let (off, moved) = hopped(shape, 300.0, 1);
        println!("put 300 along: drawn at most {off:.2} from where the page has them, {moved:.1} in a frame");
        // Never drawn further from where they are than a second of their own walking. (It was
        // most of the 300, eased away over a quarter of a second: a slide across the map.)
        assert!(off <= WALK + 1.0, "{off}");
        assert!(moved > 250.0, "there in one frame: {moved}");
    }
}

#[test]
fn corrections_do_not_pile_up_past_a_second_of_walking() {
    // Five and a half along, ten times a second: each is less than a second's walk, and eased.
    for shape in [STEADY, BAD] {
        let (off, moved) = hopped(shape, 5.5, 30);
        println!(
            "put 5.5 along 30 times: drawn at most {off:.2} from where the page has them, {moved:.2} in a frame"
        );
        assert!(off <= WALK + 1.0, "{off}");
    }
}

/// The twin: what is less than that is eased as it ever was, on a good line and a bad one. The
/// cap takes nothing from a player who is only mispredicted a little.
#[test]
fn a_small_correction_is_still_eased_on_any_line() {
    for shape in [STEADY, BAD] {
        let (off, moved) = hopped(shape, 2.0, 1);
        println!("put 2 along: drawn at most {off:.2} from where the page has them, {moved:.2} in a frame");
        // Not there at once: the two units are covered over some frames.
        assert!(off > 1.0 && moved < 1.0, "{off} {moved}");
    }
}

/// A player holding `held` for three seconds is put `to` from where they are, once. The most
/// they were then drawn to move in a frame each way, and the furthest they were drawn from where
/// their page has them each way from the frame after the one that learnt of it.
fn put(shape: Shape, held: Go, to: Hop) -> ([f32; 2], [f32; 2]) {
    let mut rig = Rig::new(Room::<Hopper>::new(1, false), 4);
    rig.held = Box::new(move |_, _| held);
    rig.join(shape);
    rig.ticks(90);
    let (mut moved, mut off, mut last) = ([0.0f32; 2], [0.0f32; 2], None::<At>);
    let mut hop = true;
    for _ in 0..120 {
        rig.tick_with(|rig, k| {
            let c = &mut rig.pages[k].client;
            if std::mem::take(&mut hop) {
                assert!(c.act(to));
            }
            let (drawn, has) = (c.me(rig.now).unwrap(), c.me_now().unwrap());
            if let Some(l) = last {
                moved = [moved[0].max((drawn.x - l.x).abs()), moved[1].max((drawn.y - l.y).abs())];
                off = [off[0].max((drawn.x - has.x).abs()), off[1].max((drawn.y - has.y).abs())];
            }
            last = Some(drawn);
        });
    }
    (moved, off)
}

/// The twin of the cap, for the ways a player has not gone themselves: pushed a little across
/// the way they walk, or while they have yet to move at all, they are eased there like anyone.
/// (The cap was each field's own pace, and nothing for one not yet moved along: a shove of two
/// units sideways was two units in one frame.)
#[test]
fn a_shove_along_a_way_the_player_has_not_gone_is_eased_too() {
    for shape in [STEADY, BAD] {
        let (moved, _) = put(shape, Go { x: 1.0, y: 0.0 }, Hop { far: 0.0, aside: 2.0 });
        println!("walking along, put 2 aside: {:.2} aside in a frame at most", moved[1]);
        assert!(moved[1] < 1.0, "{moved:?}");
        let (moved, _) = put(shape, Go::default(), Hop { far: 0.5, aside: 0.5 });
        println!("standing, put 0.5 each way: {:.2} and {:.2} in a frame at most", moved[0], moved[1]);
        assert!(moved[0] < 0.25 && moved[1] < 0.25, "{moved:?}");
    }
}

/// And put far one way and a little the other, they are drawn at the new place at once: not
/// there along one way and still sliding along the other.
#[test]
fn a_player_put_far_is_there_at_once_every_way() {
    for shape in [STEADY, BAD] {
        let (moved, off) = put(shape, Go { x: 0.7, y: 0.7 }, Hop { far: 300.0, aside: 4.0 });
        println!(
            "walking aslant, put 300 along and 4 aside: {:.1} and {:.2} in a frame; then drawn {:.2} and {:.2} off",
            moved[0], moved[1], off[0], off[1]
        );
        assert!(moved[0] > 250.0 && moved[1] > 3.0, "{moved:?}");
    }
}
